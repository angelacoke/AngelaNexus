//! Managed-script engine for the Nexus unified kernel.
//!
//! Runs a mihomo-style override script — a JavaScript source that defines
//! `main(config)` (optionally `main(config, context)`) and returns the
//! transformed config object — inside a sandboxed QuickJS runtime
//! (via `rquickjs`), and hands the result back as a [`serde_json::Value`]
//! or as YAML text.
//!
//! The bundled script is the HiClash managed script, shipped verbatim in
//! `assets/managed.js` (see the crate README for provenance and license).
//! [`ScriptEngine::run_managed`] runs it; [`ScriptEngine::run`] runs any
//! script with the same interface.
//!
//! # Sandbox contract
//!
//! - **No host capabilities.** The context is created with ECMAScript
//!   intrinsics only. This crate registers no host functions, and the
//!   `rquickjs` build has no module loader (`loader`/`dyn-load` features
//!   off), so scripts have no network, no filesystem, no `require`, no
//!   `process`, no timers. The only way in or out is the JSON value passed
//!   to `main` and the JSON value it returns.
//! - **Bounded execution.** Every run has a wall-clock timeout (enforced
//!   through the QuickJS interrupt handler), a heap limit, and a stack
//!   limit. Defaults: 5 s, 64 MiB, 1 MiB; see [`ScriptEngine`].
//! - **Fail-closed.** A syntax error, a thrown exception, a missing
//!   `main`, a non-object return value, a timeout, or an out-of-memory
//!   abort all return an explicit [`ScriptError`]. There is no silent
//!   fallback to the input config: the caller decides what a failed
//!   script means, with the error in hand.
//! - **Plain data only.** Config crosses the boundary as JSON text
//!   (`JSON.parse` in, `JSON.stringify` out), so the result is always a
//!   plain JSON object — functions, class instances, and circular
//!   structures cannot leak back into the kernel. Node names and other
//!   strings are standard UTF-8 end to end (emoji included).
//!
//! Each run uses a fresh runtime and context; no state survives between
//! runs, and a runaway script cannot poison the next one.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Exception, Runtime, Value as JsValue};
use serde_json::Value;
use thiserror::Error;

/// The bundled HiClash managed script, verbatim from
/// `dukangalex/HiClash` `Script/mihomoScript.js` (see
/// `assets/managed.meta.json` and the crate README for provenance and
/// license). Defines `main(config, context)` and generates the full
/// mihomo config, including ~40 `rule-providers`.
pub const MANAGED_SCRIPT: &str = include_str!("../assets/managed.js");

/// Provenance metadata for [`MANAGED_SCRIPT`], as shipped next to it.
pub const MANAGED_SCRIPT_META: &str = include_str!("../assets/managed.meta.json");

/// Default wall-clock budget for one script run. The bundled managed
/// script transforms a typical subscription in well under 100 ms; 5 s
/// leaves generous headroom for very large node lists while still
/// bounding a runaway script.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default QuickJS heap limit for one run.
pub const DEFAULT_MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// Default QuickJS stack limit for one run.
pub const DEFAULT_MAX_STACK_SIZE: usize = 1024 * 1024;

/// Hard cap on script source size accepted by [`ScriptEngine::run`].
/// The bundled script is ~128 KiB.
pub const MAX_SCRIPT_BYTES: usize = 8 * 1024 * 1024;

/// Hard cap on the serialized input config size.
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;

/// Runs abandoned after a hard timeout (C builtin never polled the
/// interrupt handler). Capped so repeated runaways cannot pile up threads.
static ABANDONED_RUNS: AtomicUsize = AtomicUsize::new(0);
const MAX_ABANDONED_RUNS: usize = 4;

/// Why a script run failed. Every variant is terminal for that run: the
/// engine never substitutes the input config or a partial result.
#[derive(Debug, Error)]
pub enum ScriptError {
    /// The script exceeded its wall-clock budget and was interrupted.
    #[error("script timed out after {0:?}")]
    Timeout(Duration),

    /// The script failed to parse, threw, or aborted (including
    /// out-of-memory under the heap limit). Carries the JavaScript
    /// error message (and stack when QuickJS provides one).
    #[error("script error: {0}")]
    Script(String),

    /// The script loaded but does not define a callable `main`.
    #[error("script does not define a callable main(config) function")]
    MissingMain,

    /// The input was not a config object, or exceeded the size caps.
    #[error("invalid input config: {0}")]
    InvalidInput(String),

    /// `main` returned something that is not a plain config object
    /// (undefined, null, an array, a scalar, or unserializable data).
    #[error("invalid script output: {0}")]
    InvalidOutput(String),

    /// The YAML input did not parse, or the result did not serialize.
    #[error("yaml error: {0}")]
    Yaml(String),

    /// The QuickJS runtime itself could not be created.
    #[error("script engine failure: {0}")]
    Engine(String),
}

/// A configured script runner. Cheap to construct; each `run` creates a
/// fresh QuickJS runtime, so one engine value can be reused freely.
#[derive(Debug, Clone)]
pub struct ScriptEngine {
    timeout: Duration,
    memory_limit: usize,
    max_stack_size: usize,
}

impl Default for ScriptEngine {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            memory_limit: DEFAULT_MEMORY_LIMIT,
            max_stack_size: DEFAULT_MAX_STACK_SIZE,
        }
    }
}

impl ScriptEngine {
    /// Engine with the default limits (5 s, 64 MiB heap, 1 MiB stack).
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the wall-clock budget for each run.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Override the QuickJS heap limit (bytes) for each run.
    pub fn with_memory_limit(mut self, memory_limit: usize) -> Self {
        self.memory_limit = memory_limit;
        self
    }

    /// Override the QuickJS stack limit (bytes) for each run.
    pub fn with_max_stack_size(mut self, max_stack_size: usize) -> Self {
        self.max_stack_size = max_stack_size;
        self
    }

    /// Run the bundled HiClash managed script over `config`.
    pub fn run_managed(&self, config: &Value) -> Result<Value, ScriptError> {
        self.run(MANAGED_SCRIPT, config)
    }

    /// Run the bundled managed script with a host `context` value, passed
    /// as `main(config, context)` — e.g.
    /// `{"customOptions": {"AI": false}}` to flip the script's toggles.
    pub fn run_managed_with_context(
        &self,
        config: &Value,
        context: &Value,
    ) -> Result<Value, ScriptError> {
        self.run_with_context(MANAGED_SCRIPT, config, Some(context))
    }

    /// Run `script` (which must define `main(config)`) over `config` and
    /// return the transformed config object.
    pub fn run(&self, script: &str, config: &Value) -> Result<Value, ScriptError> {
        self.run_with_context(script, config, None)
    }

    /// Like [`ScriptEngine::run`], with an optional host `context` value
    /// passed as the second argument to `main`.
    pub fn run_with_context(
        &self,
        script: &str,
        config: &Value,
        context: Option<&Value>,
    ) -> Result<Value, ScriptError> {
        if script.len() > MAX_SCRIPT_BYTES {
            return Err(ScriptError::InvalidInput(format!(
                "script is {} bytes, limit is {MAX_SCRIPT_BYTES}",
                script.len()
            )));
        }
        if !config.is_object() {
            return Err(ScriptError::InvalidInput(
                "config must be a JSON object".to_string(),
            ));
        }
        let input_json =
            serde_json::to_string(config).map_err(|e| ScriptError::InvalidInput(e.to_string()))?;
        if input_json.len() > MAX_INPUT_BYTES {
            return Err(ScriptError::InvalidInput(format!(
                "serialized config is {} bytes, limit is {MAX_INPUT_BYTES}",
                input_json.len()
            )));
        }
        let context_json = match context {
            Some(value) => Some(
                serde_json::to_string(value)
                    .map_err(|e| ScriptError::InvalidInput(e.to_string()))?,
            ),
            None => None,
        };

        // Isolated execution: QuickJS polls the interrupt handler only from
        // its bytecode loop; long C builtins (e.g. catastrophic RegExp
        // backtracking) never poll it and would pin the caller past the
        // timeout. Running on a worker thread lets the caller return
        // Timeout at the deadline regardless; the abandoned run stays
        // heap/stack capped and is counted (see MAX_ABANDONED_RUNS).
        if ABANDONED_RUNS.load(Ordering::SeqCst) >= MAX_ABANDONED_RUNS {
            return Err(ScriptError::Engine(
                "too many abandoned script runs still executing".to_string(),
            ));
        }
        let (tx, rx) = mpsc::channel::<Result<String, ScriptError>>();
        let script_owned = script.to_string();
        let (timeout, memory_limit, max_stack_size) =
            (self.timeout, self.memory_limit, self.max_stack_size);
        std::thread::spawn(move || {
            let result = run_isolated(
                &script_owned,
                &input_json,
                context_json.as_deref(),
                timeout,
                memory_limit,
                max_stack_size,
            );
            if tx.send(result).is_err() {
                ABANDONED_RUNS.fetch_sub(1, Ordering::SeqCst);
            }
        });
        let output_json = match rx.recv_timeout(timeout + Duration::from_millis(250)) {
            Ok(result) => result?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                ABANDONED_RUNS.fetch_add(1, Ordering::SeqCst);
                return Err(ScriptError::Timeout(timeout));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ScriptError::Engine(
                    "script worker thread died".to_string(),
                ));
            }
        };

        let output: Value = serde_json::from_str(&output_json)
            .map_err(|e| ScriptError::InvalidOutput(format!("result is not valid JSON: {e}")))?;
        if !output.is_object() {
            return Err(ScriptError::InvalidOutput(
                "main(config) must return a config object".to_string(),
            ));
        }
        Ok(output)
    }

    /// YAML in, YAML out: parse `config_yaml`, run `script` over it, and
    /// serialize the transformed config back to YAML text. Uses the same
    /// YAML backend as the rest of the kernel (`serde-saphyr`).
    pub fn run_yaml(&self, script: &str, config_yaml: &str) -> Result<String, ScriptError> {
        let config: Value =
            serde_saphyr::from_str(config_yaml).map_err(|e| ScriptError::Yaml(e.to_string()))?;
        let output = self.run(script, &config)?;
        serde_saphyr::to_string(&output).map_err(|e| ScriptError::Yaml(e.to_string()))
    }

    /// [`ScriptEngine::run_yaml`] with the bundled managed script.
    pub fn run_managed_yaml(&self, config_yaml: &str) -> Result<String, ScriptError> {
        self.run_yaml(MANAGED_SCRIPT, config_yaml)
    }
}

/// Internal run failure: either a JavaScript exception whose thrown
/// value still has to be read out of the context, or an already-public
/// error.
enum RunFailure {
    Js(rquickjs::Error),
    Public(ScriptError),
}

impl From<ScriptError> for RunFailure {
    fn from(err: ScriptError) -> Self {
        RunFailure::Public(err)
    }
}

impl RunFailure {
    fn into_public(self, ctx: &Ctx<'_>) -> ScriptError {
        match self {
            RunFailure::Public(err) => err,
            RunFailure::Js(err) => {
                // The eval error itself is just "Exception"; the thrown
                // value is retrieved from the context.
                let thrown = ctx.catch();
                if let Some(exception) = thrown
                    .as_object()
                    .and_then(|obj| Exception::from_object(obj.clone()))
                {
                    let message = exception
                        .message()
                        .unwrap_or_else(|| "unknown JavaScript error".to_string());
                    return match exception.stack() {
                        Some(stack) if !stack.trim().is_empty() => {
                            ScriptError::Script(format!("{message}\n{stack}"))
                        }
                        _ => ScriptError::Script(message),
                    };
                }
                if let Some(text) = thrown.as_string().and_then(|s| s.to_string().ok()) {
                    return ScriptError::Script(text);
                }
                if thrown.is_undefined() || thrown.is_null() {
                    // No thrown value captured: a conversion or engine
                    // error rather than a script exception.
                    return ScriptError::Script(err.to_string());
                }
                ScriptError::Script(format!("script threw a non-Error value: {thrown:?}"))
            }
        }
    }
}


fn run_isolated(
    script: &str,
    input_json: &str,
    context_json: Option<&str>,
    timeout: Duration,
    memory_limit: usize,
    max_stack_size: usize,
) -> Result<String, ScriptError> {
    let runtime = Runtime::new().map_err(|e| ScriptError::Engine(format!("runtime: {e}")))?;
    runtime.set_memory_limit(memory_limit);
    runtime.set_max_stack_size(max_stack_size);
    let timed_out = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + timeout;
    let flag = Arc::clone(&timed_out);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        if Instant::now() >= deadline {
            flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    })));
    let context_obj =
        Context::full(&runtime).map_err(|e| ScriptError::Engine(format!("context: {e}")))?;
    context_obj.with(|ctx| {
        run_in_context(&ctx, script, input_json, context_json).map_err(|err| {
            if timed_out.load(Ordering::SeqCst) {
                ScriptError::Timeout(timeout)
            } else {
                err.into_public(&ctx)
            }
        })
    })
}

/// Evaluate the script, verify `main`, then call it through the JSON
/// bridge. Returns the `JSON.stringify` of the result.
fn run_in_context(
    ctx: &Ctx<'_>,
    script: &str,
    input_json: &str,
    context_json: Option<&str>,
) -> Result<String, RunFailure> {
    ctx.eval::<(), _>(script).map_err(RunFailure::Js)?;

    let main: JsValue<'_> = ctx.globals().get("main").map_err(RunFailure::Js)?;
    if !main.is_function() {
        return Err(ScriptError::MissingMain.into());
    }

    // The input JSON text is embedded as a JSON string literal (itself
    // JSON-escaped), so no config content can break out of the literal.
    // The wrapper rejects non-object results inside the sandbox, where
    // the distinction undefined/null/array/scalar is still visible.
    let input_literal =
        serde_json::to_string(input_json).map_err(|e| ScriptError::InvalidInput(e.to_string()))?;
    let context_arg = match context_json {
        Some(json) => {
            let literal = serde_json::to_string(json)
                .map_err(|e| ScriptError::InvalidInput(e.to_string()))?;
            format!("JSON.parse({literal})")
        }
        None => "undefined".to_string(),
    };
    let call = format!(
        "(function () {{\n\
           var result = main(JSON.parse({input_literal}), {context_arg});\n\
           if (result !== null && (typeof result === 'object' ||\n\
               typeof result === 'function') &&\n\
               typeof result.then === 'function') {{\n\
             throw new Error('main(config) must return a config object synchronously; async/Promise results are not supported');\n\
           }}\n\
           if (result === undefined || result === null ||\n\
               typeof result !== 'object' || Array.isArray(result)) {{\n\
             throw new Error('main(config) must return a config object');\n\
           }}\n\
           return JSON.stringify(result);\n\
         }})()"
    );
    let output: String = ctx.eval(call.as_str()).map_err(RunFailure::Js)?;
    Ok(output)
}
