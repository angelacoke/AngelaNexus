//! Acceptance tests for the managed-script engine.
//!
//! All node data here is synthetic (example.com, placeholder passwords);
//! no real subscription content belongs in this repository.

use std::time::{Duration, Instant};

use nexus_script::{ScriptEngine, ScriptError, MANAGED_SCRIPT};
use serde_json::{json, Value};

fn synthetic_config() -> Value {
    json!({
        "proxies": [
            {"name": "🇭🇰 香港 01", "type": "ss", "server": "example.com", "port": 443,
             "cipher": "aes-128-gcm", "password": "placeholder"},
            {"name": "🇭🇰 香港 02", "type": "ss", "server": "example.com", "port": 443,
             "cipher": "aes-128-gcm", "password": "placeholder"},
            {"name": "🇯🇵 日本 01", "type": "ss", "server": "example.com", "port": 443,
             "cipher": "aes-128-gcm", "password": "placeholder"},
            {"name": "🇺🇸 美国 01", "type": "ss", "server": "example.com", "port": 443,
             "cipher": "aes-128-gcm", "password": "placeholder"},
            {"name": "🇸🇬 新加坡 01", "type": "ss", "server": "example.com", "port": 443,
             "cipher": "aes-128-gcm", "password": "placeholder"},
            {"name": "🇹🇼 台湾 01", "type": "ss", "server": "example.com", "port": 443,
             "cipher": "aes-128-gcm", "password": "placeholder"}
        ]
    })
}

#[test]
fn managed_script_generates_rule_providers() {
    let engine = ScriptEngine::new();
    let out = engine
        .run_managed(&synthetic_config())
        .expect("managed script should run");

    let providers = out["rule-providers"]
        .as_object()
        .expect("rule-providers must be an object");
    // The bundled script generates 40 providers with default toggles;
    // allow drift from script updates but not a collapse.
    assert!(
        (35..=45).contains(&providers.len()),
        "expected ~40 rule-providers, got {}: {:?}",
        providers.len(),
        providers.keys().collect::<Vec<_>>()
    );
    for (name, provider) in providers {
        assert_eq!(
            provider["type"], "http",
            "provider {name} should be an http rule-provider"
        );
        assert!(
            provider["url"]
                .as_str()
                .is_some_and(|u| u.starts_with("https://")),
            "provider {name} should carry an https url"
        );
    }

    let groups = out["proxy-groups"].as_array().expect("proxy-groups array");
    let group_names: Vec<&str> = groups.iter().filter_map(|g| g["name"].as_str()).collect();
    for expected in ["默认代理", "手动选择", "自动选择", "直连", "漏网之鱼"] {
        assert!(group_names.contains(&expected), "missing group {expected}");
    }
    // Region groups are derived from the (emoji) node names.
    for expected in ["香港", "日本", "美国", "新加坡", "台湾"] {
        assert!(
            group_names.contains(&expected),
            "missing region group {expected}"
        );
    }

    let rules = out["rules"].as_array().expect("rules array");
    assert!(
        rules.len() > 50,
        "expected a full rule list, got {}",
        rules.len()
    );
    assert!(
        rules
            .last()
            .and_then(Value::as_str)
            .is_some_and(|r| r.starts_with("MATCH,")),
        "last rule must be the MATCH fallback"
    );

    // Emoji node names survive the round trip byte-for-byte.
    let proxies = out["proxies"].as_array().expect("proxies array");
    let names: Vec<&str> = proxies.iter().filter_map(|p| p["name"].as_str()).collect();
    assert!(
        names.contains(&"🇭🇰 香港 01"),
        "emoji node name mangled: {names:?}"
    );
    assert!(
        names.contains(&"🇯🇵 日本 01"),
        "emoji node name mangled: {names:?}"
    );
}

#[test]
fn managed_script_yaml_round_trip() {
    let yaml = "\
proxies:
  - name: 🇭🇰 香港 01
    type: ss
    server: example.com
    port: 443
    cipher: aes-128-gcm
    password: placeholder
  - name: 🇯🇵 日本 01
    type: ss
    server: example.com
    port: 443
    cipher: aes-128-gcm
    password: placeholder
";
    let engine = ScriptEngine::new();
    let out_yaml = engine
        .run_managed_yaml(yaml)
        .expect("yaml run should succeed");
    assert!(
        out_yaml.contains("rule-providers:"),
        "yaml output missing rule-providers"
    );
    assert!(
        out_yaml.contains("🇭🇰 香港 01"),
        "yaml output mangled emoji name"
    );

    // And it parses back into the same shape.
    let reparsed: Value = serde_saphyr::from_str(&out_yaml).expect("output yaml must parse");
    assert!(reparsed["rule-providers"]
        .as_object()
        .is_some_and(|o| o.len() >= 35));
}

#[test]
fn managed_script_custom_options_context() {
    let engine = ScriptEngine::new();
    let out = engine
        .run_managed_with_context(
            &synthetic_config(),
            &json!({"customOptions": {"AI": false, "AdBlock": false}}),
        )
        .expect("context run should succeed");
    let group_names: Vec<&str> = out["proxy-groups"]
        .as_array()
        .expect("proxy-groups array")
        .iter()
        .filter_map(|g| g["name"].as_str())
        .collect();
    assert!(
        !group_names.contains(&"AI"),
        "AI group should be toggled off"
    );
    assert!(
        !group_names.contains(&"AdBlock"),
        "AdBlock group should be toggled off"
    );
    assert!(group_names.contains(&"默认代理"));
}

#[test]
fn bad_script_fails_closed_with_message() {
    let engine = ScriptEngine::new();
    let config = synthetic_config();

    // Syntax error.
    let err = engine
        .run("function main(config) { return ;;; }", &config)
        .unwrap_err();
    assert!(matches!(err, ScriptError::Script(_)), "syntax error: {err}");

    // Runtime throw: the message must reach the caller, not a fallback.
    let err = engine
        .run(
            "function main(config) { throw new Error('boom-marker'); }",
            &config,
        )
        .unwrap_err();
    match &err {
        ScriptError::Script(message) => {
            assert!(message.contains("boom-marker"), "message lost: {message}");
        }
        other => panic!("expected Script error, got {other:?}"),
    }

    // No main at all.
    let err = engine.run("const x = 1;", &config).unwrap_err();
    assert!(
        matches!(err, ScriptError::MissingMain),
        "missing main: {err}"
    );

    // main returns non-objects.
    for script in [
        "function main(config) { return undefined; }",
        "function main(config) { return null; }",
        "function main(config) { return [1, 2, 3]; }",
        "function main(config) { return 'nope'; }",
    ] {
        let err = engine.run(script, &config).unwrap_err();
        assert!(
            matches!(err, ScriptError::Script(_) | ScriptError::InvalidOutput(_)),
            "{script} -> {err}"
        );
    }

    // Circular result cannot serialize: explicit error, no partial config.
    let err = engine
        .run(
            "function main(config) { const o = {}; o.self = o; return o; }",
            &config,
        )
        .unwrap_err();
    assert!(matches!(err, ScriptError::Script(_)), "circular: {err}");

    // Unknown custom option in the bundled script also fails closed.
    let err = engine
        .run_managed_with_context(&config, &json!({"customOptions": {"不存在的开关": true}}))
        .unwrap_err();
    assert!(
        matches!(err, ScriptError::Script(_)),
        "unknown option: {err}"
    );
}

#[test]
fn timeout_interrupts_runaway_script() {
    let engine = ScriptEngine::new().with_timeout(Duration::from_millis(300));
    let started = Instant::now();
    let err = engine
        .run(
            "function main(config) { while (true) {} }",
            &synthetic_config(),
        )
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        matches!(err, ScriptError::Timeout(_)),
        "expected Timeout, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "interrupt took too long: {elapsed:?}"
    );

    // A fresh run on the same engine is unaffected.
    let out = engine
        .run(
            "function main(config) { return { ok: true }; }",
            &synthetic_config(),
        )
        .expect("engine must stay usable after a timeout");
    assert_eq!(out["ok"], true);
}

#[test]
fn sandbox_has_no_host_capabilities() {
    let engine = ScriptEngine::new();
    let probe = "\
function main(config) {
  return {
    fetch: typeof fetch,
    require: typeof require,
    process: typeof process,
    Deno: typeof Deno,
    Bun: typeof Bun,
    setTimeout: typeof setTimeout,
    XMLHttpRequest: typeof XMLHttpRequest,
    WebSocket: typeof WebSocket
  };
}";
    let out = engine
        .run(probe, &synthetic_config())
        .expect("probe should run");
    for key in [
        "fetch",
        "require",
        "process",
        "Deno",
        "Bun",
        "setTimeout",
        "XMLHttpRequest",
        "WebSocket",
    ] {
        assert_eq!(out[key], "undefined", "{key} must not exist in the sandbox");
    }
}

#[test]
fn memory_limit_aborts_allocation_bomb() {
    let engine = ScriptEngine::new()
        .with_timeout(Duration::from_secs(10))
        .with_memory_limit(16 * 1024 * 1024);
    let bomb = "\
function main(config) {
  const chunks = [];
  while (true) { chunks.push(new Array(1024 * 1024).fill(1)); }
}";
    let err = engine.run(bomb, &synthetic_config()).unwrap_err();
    assert!(
        matches!(err, ScriptError::Script(_) | ScriptError::Timeout(_)),
        "allocation bomb must fail closed, got {err:?}"
    );
}

#[test]
fn invalid_input_is_rejected_before_running() {
    let engine = ScriptEngine::new();
    let err = engine.run(MANAGED_SCRIPT, &json!([1, 2, 3])).unwrap_err();
    assert!(matches!(err, ScriptError::InvalidInput(_)), "{err}");

    let err = engine
        .run_yaml(MANAGED_SCRIPT, "proxies: [unclosed")
        .unwrap_err();
    assert!(matches!(err, ScriptError::Yaml(_)), "{err}");
}

#[test]
fn async_main_result_is_rejected() {
    let engine = ScriptEngine::new();
    for script in [
        "async function main(config) { return { ok: true }; }",
        "function main(config) { return Promise.resolve({ ok: true }); }",
        "function main(config) { return { then: function () {} }; }",
    ] {
        let err = engine.run(script, &synthetic_config()).unwrap_err();
        assert!(err.to_string().contains("synchronously"), "{script} -> {err}");
    }
}

#[test]
fn timeout_bounds_c_builtin_long_scan() {
    // Catastrophic RegExp backtracking runs in C and never polls the
    // QuickJS interrupt handler; thread isolation must still return
    // Timeout promptly instead of pinning the caller.
    let engine = ScriptEngine::new().with_timeout(Duration::from_millis(300));
    let started = Instant::now();
    let err = engine
        .run(
            "function main(config) { return { hit: /(a+)+$/.test('a'.repeat(40) + 'b') }; }",
            &synthetic_config(),
        )
        .unwrap_err();
    assert!(matches!(err, ScriptError::Timeout(_)), "got {err:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
}
