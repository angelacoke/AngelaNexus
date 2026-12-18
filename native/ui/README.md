# AngelaNexus final UI (Slint)

English | [简体中文](README_zh_CN.md)

All-Rust UI layer built with Slint. Final form:

- Four pages + bottom bar: **Home / Proxy / Subscription / Settings**
- Twelve zodiac dark themes, dark-only, no watermark,
  default **Monkey · Olive**
- Ship-wheel icon: `assets/icon.svg` (source),
  `res/drawable/ic_launcher.xml` vector launcher icon
- Subscription page: paste subscription content / share links / node
  lines (multi-line) to import through the local-conversion parser
  (`nexus-import`); a bare subscription URL is explicitly reported as
  not fetched yet — paste the content instead
- Proxy page lists the real imported nodes (no sample data); no nodes
  yet means an explicit "import first" empty state
- **Managed script** and **Local convert** are separate, independent
  switch pages: the managed script handles overrides and routing,
  local convert turns other formats into the app-usable format. Both
  switches are wired into the pipeline and persist (see below)
- Settings page: theme picker (twelve-zodiac grid), managed script,
  local convert, about

## Layout

```
native/ui/
├── Cargo.toml          # package angelanexus-ui, cdylib + rlib
├── build.rs            # slint-build compiles ui/main.slint
├── src/lib.rs          # entry, import/connect pipeline, persistence
├── src/control.rs      # kernel process + loopback REST control API
├── ui/main.slint       # four pages + subpages + themes
├── assets/icon.svg     # ship-wheel icon source
├── res/                # Android launcher icons
└── AndroidManifest.xml # standalone UI manifest (merge with native/android)
```

## Build

Host-side check (validates Slint compilation and Rust wiring):

```sh
cd native/ui
cargo check
```

Android (arm64) shared library:

```sh
rustup target add aarch64-linux-android
# Requires the Android NDK and a configured linker
# (.cargo/config.toml or environment variables)
cargo build --release --target aarch64-linux-android
```

The resulting `libangelanexus_ui.so` loads via
`android.app.NativeActivity`; `android_main` lives in `src/lib.rs`.
Do **not** merge this directory's `AndroidManifest.xml` into
`native/android` as-is: that Gradle app does not package
`libangelanexus_ui.so` yet, so merging would add a second launcher
that cannot load. Integration must first bundle the `.so` into the
APK and route the existing launcher to `NativeActivity`; only then
drop the standalone LAUNCHER declaration here.

Offline builds: dependencies are `slint` / `slint-build` 1.19,
`serde` / `serde_json`, and the in-tree path crates `nexus-import` /
`nexus-script`.
On a networked machine run `cargo vendor`, write the printed
`.cargo/config.toml` snippet pointing at the vendor directory, then
`cargo check --offline` works without network.

## Wired behavior

- **Import**: pasted content goes through `nexus_import::parse_subscription`.
  The result line states format, node count, and diagnostics count;
  failures state the reason and never overwrite existing nodes. Nodes
  persist to `nodes.json` in the app-private directory (credentials
  stay on-device, never logged) and are restored on restart.
- **Local convert off**: only Clash YAML (`clashyaml`) is accepted;
  any other format is explicitly rejected.
- **Managed script on**: before connecting, the generated config runs
  through `nexus_script::ScriptEngine::run_managed_yaml`. On failure
  the connection is refused with an explicit message — never a silent
  fallback to the untransformed config. The control plane (mixed
  port, loopback bind, external-controller, secret) is re-pinned
  after the transform so health checks and node selection keep working.
- **Connect**: with imported nodes, the kernel starts from
  `nexus_import::to_mihomo_config` output (fail-closed: no DIRECT,
  `MATCH,Proxy`); a manually selected node is applied via the loopback
  control API (`PUT /proxies/Proxy`), otherwise auto-select
  (url-test) applies. With no nodes, the synthetic loopback-node
  config is used and the status line says so. Any failure returns the
  UI to disconnected — no crash, no direct fallback.
- **Persistence**: managed-script / local-convert switches, theme
  choice, and manual node selection persist to `settings.json` in the
  app-private directory and are restored on restart.

## Not yet verified / not yet wired

- **Subscription URL fetching is not wired**: pasting a bare
  http(s) subscription URL reports "URL 抓取未接，请粘贴订阅内容"
  instead of pretending to import. Paste the subscription content,
  share links, or node lines.
- **No latency figures**: the proxy list shows protocol and
  server:port only; nothing unmeasured is displayed.
- **Milestone trial APK**: `build-android-apk.sh` builds the kernel
  and UI for aarch64-linux-android and packages both `.so` files into a
  NativeActivity APK (trial package `app.angelanexus.milestone1`,
  minSdk 28, version 0.2.0 / versionCode 2; the Skia symbol shim in
  `src/lib.rs` must stay). The Gradle app in `native/android` does not
  yet package these libraries (its libXray/libbox AARs are also
  absent), so launcher routing there remains pending. Host-side
  synthetic-node loopback evidence:
  `native/scripts/milestone1-loopback.py`. **Real-node import,
  managed-script transform, and node selection are not device-tested
  yet**; host `cargo check` / unit tests cover the wiring logic.
- No desktop backend: dependencies carry only the Android activity
  backend; desktop runs need an added winit backend feature.
