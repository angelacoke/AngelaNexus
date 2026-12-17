# AngelaNexus Third-Party License Inventory

This file records third-party components that have been positively identified from the current repository manifests. It is an inventory, not a replacement for each component's own license text.

## Directly identified dependencies

| Component | Current evidence | License status | Notes |
|---|---|---|---|
| js-yaml | root package.json | MIT | Used by the JavaScript core dependency set. Exact transitive dependency inventory must be regenerated from the lockfile when a lockfile is added. |
| esbuild | root package.json (devDependency) | MIT | Build-time tooling only; license as recorded in package-lock.json. |
| AndroidX Activity Compose | native/android/app/build.gradle.kts | Apache-2.0 family | Android dependency. Exact resolved version is declared by the repository build file. |
| AndroidX Compose UI | native/android/app/build.gradle.kts | Apache-2.0 family | Android dependency. Exact resolved version is declared through the Compose BOM. |
| AndroidX Compose Material / Material3 | native/android/app/build.gradle.kts | Apache-2.0 family | Android dependency. Exact resolved versions are governed by the Compose BOM where applicable. |
| AndroidX Compose BOM | native/android/app/build.gradle.kts | Apache-2.0 family | Dependency platform. |
| rquickjs / rquickjs-core / rquickjs-sys 0.12.2 | native/kernel/Cargo.toml, crates/nexus-script | MIT | QuickJS bindings for the managed-script engine; default features only (no module loader). |
| QuickJS (vendored in rquickjs-sys) | native/kernel/crates/nexus-script (via rquickjs-sys) | MIT | JavaScript engine by Fabrice Bellard, Charlie Gordon, Ben Noordhuis; license text inside the rquickjs-sys crate. |
| HiClash managed script (assets/managed.js) | native/kernel/crates/nexus-script/assets/ | MIT (AIsouler, dukangalex) | Verbatim copy of dukangalex/HiClash Script/mihomoScript.js (efe2e1f, 2026-11-28); provenance in assets/managed.meta.json and the crate README. Contains no private configuration. |

## Runtime kernels

| Component | License | Notes |
|---|---|---|
| Mihomo | GPL-3.0 | Embedded/native runtime integration; see docs/upstream/MIHOMO_ANDROID_RUNTIME_COMPLIANCE.json for the pinned revision and distribution gate. |
| sing-box | GPL-3.0-or-later | Runtime integration target; exact obligations recorded against the exact upstream revision actually distributed. |
| Xray-core / REALITY | MPL-2.0 | File-level copyleft; file-level license declarations are preserved as-is when combined into a GPL-3.0 distribution. |

AngelaNexus original source code is GPL-3.0 (see the repository-root LICENSE file). Third-party components above and in the dependency table retain their own licenses; inclusion in an AngelaNexus distribution does not relicense them. Exact license obligations for runtime kernels must be recorded against the exact upstream revision, source, binaries, or other redistributable artifacts actually introduced.

## Important limitation

This inventory is intentionally conservative. It does not claim that the entries above are the complete transitive dependency set. A release-grade Software Bill of Materials (SBOM) and machine-generated license report must be produced from the resolved dependency graph before release.

## Verification sources

- GNU General Public License v3.0: https://www.gnu.org/licenses/gpl-3.0.html
- Mozilla Public License 2.0: https://www.mozilla.org/en-US/MPL/2.0/
- Apache License 2.0 (AndroidX components): https://www.apache.org/licenses/LICENSE-2.0
- js-yaml project license metadata: https://github.com/nodeca/js-yaml
- AndroidX licensing information: https://developer.android.com/jetpack/androidx
