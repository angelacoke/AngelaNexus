# AngelaNexus final UI (Slint)

English | [简体中文](README_zh_CN.md)

All-Rust UI layer built with Slint. Final form:

- Four pages + bottom bar: **Home / Proxy / Subscription / Settings**
- Twelve zodiac dark themes, dark-only, no watermark,
  default **Monkey · Olive**
- Ship-wheel icon: `assets/icon.svg` (source),
  `res/drawable/ic_launcher.xml` vector launcher icon
- Subscription page: import entry (paste a subscription link)
- **Managed script** and **Local convert** are separate, independent
  switch pages: the managed script handles overrides and routing,
  local convert turns other formats into the app-usable format
- Settings page: theme picker (twelve-zodiac grid), managed script,
  local convert, about

## Layout

```
native/ui/
├── Cargo.toml          # package angelanexus-ui, cdylib + rlib
├── build.rs            # slint-build compiles ui/main.slint
├── src/lib.rs          # entry point and callback wiring (skeleton)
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

Offline builds: the only dependencies are `slint` / `slint-build` 1.19.
On a networked machine run `cargo vendor`, write the printed
`.cargo/config.toml` snippet pointing at the vendor directory, then
`cargo check --offline` works without network.

## Not yet verified / not yet wired

- **Connect button wired to the kernel control API (milestone 1)**:
  `src/control.rs` spawns the unified kernel packaged in the APK as
  `lib/arm64-v8a/libmeow.so` (meow-app minimal PIE), writes a synthetic
  loopback-node config (no real subscription, no DIRECT in the proxy
  group) into the app-private directory, and health-checks the loopback
  REST controller (`/version`). Any failure returns the UI to
  disconnected with a status line — fail-closed, no crash, no direct
  fallback. Proxy list and latency figures remain sample data.
- **Subscription import is not wired to the import pipeline**: the
  entry and callback exist; the link is neither stored nor logged.
  Real import (fetch, local conversion, storage) awaits control-layer
  wiring.
- **Managed-script / local-convert switches hold local state only**;
  they are not yet linked to the kernel script engine or import
  pipeline and do not persist across restarts.
- **Theme selection does not persist**; restart returns to the
  Monkey · Olive default.
- **Milestone-1 trial APK**: `build-android-apk.sh` builds the kernel
  and UI for aarch64-linux-android and packages both `.so` files into a
  NativeActivity APK (trial package `app.angelanexus.milestone1`,
  minSdk 28; the Skia symbol shim in `src/lib.rs` must stay). The
  Gradle app in `native/android` does not yet package these libraries
  (its libXray/libbox AARs are also absent), so launcher routing there
  remains pending. Host-side synthetic-node loopback evidence:
  `native/scripts/milestone1-loopback.py`. **Not device-tested yet.**
- No desktop backend: dependencies carry only the Android activity
  backend; desktop runs need an added winit backend feature.
