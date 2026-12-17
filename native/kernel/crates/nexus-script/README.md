# nexus-script

Managed-script engine for the Nexus unified kernel: runs a mihomo-style
override script — JavaScript defining `main(config)` (optionally
`main(config, context)`) and returning the transformed config object —
in a sandboxed QuickJS runtime, and returns the result as a
`serde_json::Value` or as YAML text.

The bundled script is the HiClash managed script: given a subscription
config it generates the full mihomo config — proxy groups (including
per-region groups derived from node names), ~40 `rule-providers`, DNS,
TUN, and the rule list ending in the `MATCH` fallback.

## Interface

```rust
use nexus_script::ScriptEngine;

let engine = ScriptEngine::new(); // 5 s timeout, 64 MiB heap, 1 MiB stack

// Bundled HiClash managed script, JSON value in/out:
let out = engine.run_managed(&config)?;

// With host context (script toggles):
let out = engine.run_managed_with_context(
    &config,
    &serde_json::json!({"customOptions": {"AI": false}}),
)?;

// Any script with the same main(config) interface:
let out = engine.run(script_source, &config)?;

// YAML text in/out (serde-saphyr, the kernel's YAML backend):
let out_yaml = engine.run_managed_yaml(&config_yaml)?;
```

## Sandbox contract

- **No host capabilities.** ECMAScript intrinsics only: no network, no
  filesystem, no `require`, no `process`, no timers, no module loader
  (the `rquickjs` `loader`/`dyn-load` features are off) and no host
  functions registered by this crate. Data crosses only as JSON text
  (`JSON.parse` in, `JSON.stringify` out), so results are always plain
  JSON objects and strings are standard UTF-8 (emoji node names pass
  through byte-for-byte).
- **Bounded execution.** Wall-clock timeout via the QuickJS interrupt
  handler (stops even `while (true) {}`), plus heap and stack limits.
  Defaults: 5 s / 64 MiB / 1 MiB, all overridable on `ScriptEngine`.
- **Fail-closed.** Syntax errors, thrown exceptions, a missing `main`,
  non-object results, timeouts, and out-of-memory aborts all return an
  explicit `ScriptError` carrying the JavaScript message. The engine
  never silently falls back to the input config; the caller decides
  what a failed script means.
- **Fresh state per run.** Each run creates a new runtime/context; a
  runaway script cannot poison the next run.

## Engine selection (measured 2026-12-17)

Candidates: **rquickjs** (QuickJS, C) vs **Boa** (pure Rust), both
asked to run the bundled `managed.js` over a synthetic config.

| | rquickjs 0.12.2 | Boa 0.21.1 (`boa_engine`) |
|---|---|---|
| Fetch | already in the local cargo cache; builds fully `--offline` | not cached; `cargo fetch` from crates.io works (~56 s) |
| Dependency graph | 14 crates (probe lockfile) | 139 crates (probe lockfile) |
| Release binary (probe: engine + serde_json, `opt-level=z`, stripped) | 1,187,288 B total | 6,359,448 B total (5.4x) |
| Build time (release, this machine, shared CPU) | ~69 s cold | ~6 m 24 s cold |
| `managed.js` result | 40 rule-providers, 38 proxy-groups, 84 rules, ~68 ms | 40 rule-providers, ~327 ms |
| Timeout | native interrupt handler polled by the bytecode loop | no equivalent preemption hook in the public API |
| Memory limit | native heap limit | no equivalent heap cap |
| License | MIT (bindings and vendored QuickJS) | MIT OR Apache-2.0 |

Decision: **rquickjs**. It is an order of magnitude smaller, builds
offline from the existing cache, runs the script in tens of
milliseconds, and — decisive for a sandbox — provides the interrupt
handler and heap limit the timeout/memory contract needs. Boa's pure
Rust implementation would avoid the C toolchain dependency, but its
size, dependency count, and missing preemption hooks lose on every
axis that matters here. Boa does run the script correctly; it is
rejected on size, build cost, speed, and the missing sandbox hooks,
not on correctness.

## Provenance and license

- This crate's own code: **GPL-3.0-only** (declared in `Cargo.toml`,
  deliberately not the workspace license). The kernel base is meow-rs
  (MIT, notices retained in `../../UPSTREAM.md`); Nexus as a whole is
  GPL-3.0 and the combined work is distributed under GPL-3.0.
- `assets/managed.js`: the HiClash managed script, copied verbatim
  (sha256 `c80d7bdfd1bd20bc4d5fe500375b2c7ab083c14ed372542c2bf8e530e024e751`)
  from the HiClash client asset snapshot, whose origin is
  `dukangalex/HiClash` `Script/mihomoScript.js` at `efe2e1f`
  (2026-11-28) per `assets/managed.meta.json`. License: **MIT**
  (AIsouler, dukangalex) per the same metadata — MIT code may be
  included in a GPL-3.0 combined work with its notice retained; this
  section and `managed.meta.json` are that notice. The script contains
  no private configuration: node data, subscriptions, and credentials
  are supplied by the host at run time, and its `customizeProxies`
  list ships empty.
- `rquickjs` / `rquickjs-core` / `rquickjs-sys` 0.12.2: **MIT**; the
  vendored QuickJS engine is MIT (Fabrice Bellard, Charlie Gordon,
  Ben Noordhuis), license text inside the `rquickjs-sys` crate.
- Updating the bundled script: replace `assets/managed.js` and
  `assets/managed.meta.json` together from the HiClash source, update
  the sha256 above, and re-run this crate's tests (the ~40
  rule-providers assertion tolerates small drift, not a collapse).

## Tests

`cargo test -p nexus-script` — managed script end-to-end (rule
providers, region groups from emoji names, YAML round trip, custom
options), bad-script fail-closed cases, timeout interruption,
sandbox capability probe, memory-limit abort, invalid input.
