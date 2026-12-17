# nexus-pipeline — import pipeline shadow mode

English | [简体中文](README_zh_CN.md)

Wires the two Nexus-owned engines into the import pipeline
**without switching any production path** (merge batch 3):

1. **Managed script** (`nexus-script`): when enabled, the bundled
   override script transforms the imported config. Failure aborts
   the run fail-closed — the pre-script config is never silently
   substituted.
2. **Rule-match shadow** (`nexus-rule-match` vs legacy
   `meow-rules`): the transformed config's `rules:` lines load
   into both engines and a caller-supplied probe set is classified
   by both. Disagreements are reported with rule index and target
   from each engine; nothing is routed by the Nexus verdict yet.

Whole-set fallback is explicit: if the Nexus engine rejects the
set as `Unsupported` (unsupplied RULE-SET provider, RULE-SET
nested in a logic rule, regexp2-only construct, …) the report
says so and the legacy engine remains authoritative. Malformed
sets report `Invalid`. `ShadowReport::gate_passed()` is the
switch gate: engine loaded **and** zero disagreements.

## Android build

`rquickjs-sys` ships no prebuilt bindings for Android targets, so
`nexus-script` enables rquickjs' `bindgen` feature for
`target_os = "android"` only. Verified 2026-12-17:
`cargo +stable build -p nexus-pipeline --target aarch64-linux-android --release`
with NDK 28 clang as linker/CC, `LIBCLANG_PATH` set, and
`BINDGEN_EXTRA_CLANG_ARGS="--sysroot=<ndk>/sysroot --target=aarch64-linux-android28"`.
Host builds keep prebuilt bindings and need no libclang.

## Not yet wired / not yet verified

- No production caller yet: the JS control layer and the Android
  app do not invoke shadow mode; hot path still routes with
  `meow-rules` only.
- Provider payloads (RULE-SET) and geo data are host-supplied via
  `LoadOptions`; the managed script's own RULE-SET references
  therefore report whole-set fallback until the host supplies
  payloads — by design, and visible in the report.
- Android: cross-compiled only, not run on a device.
