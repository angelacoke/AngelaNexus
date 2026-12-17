# Upstream base record

- Project: meow-rs (https://github.com/meow-rs/meow-rs)
- License: MIT
- Copyright: Copyright (c) 2026 Max Lv
- Pinned base commit: 8d80e2a (perf(relay): add lock-free ProxyConn split and general Phase-2 dual-task relay (#1184))
- Latest release at adoption: v0.31.3 (2026-12-15)
- Adoption decision: 2026-12-16, unified kernel base (K0 evaluation)
- Decoupled maintenance: no auto-sync; upstream changes reviewed and
  absorbed selectively with attribution retained.

MIT License text (retained as required):

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Import record (2026-12-17)

Base imported into `native/kernel/` from the pinned checkout (8d80e2a):
`crates/` (all 17 workspace crates), `Cargo.toml`, `Cargo.lock`, `LICENSE`
(MIT original retained), `rust-toolchain.toml`, `config.example.yaml`,
`tests/`, `.cargo/` (musl CFLAGS + cargo-audit ignores, build config),
and `scripts/` helpers (see below).

Not imported: `website/`, `openwrt/`, `bench/` + `bench.sh` + `config-bench*.yaml`,
`docs/` (documentation site), `AGENTS.md` / `CLAUDE.md` (upstream agent
instructions), `CHANGELOG.md`, `CONTRIBUTING.md`, upstream `README.md`,
`.github/`, `scripts/release/` (upstream release flow tied to its
CHANGELOG/workflows; Nexus releases follow the project flow).

Scripts kept, with reasons: `build-armv7-musl.sh` (cross-build),
`fetch-wintun.sh` (Windows TUN build dependency),
`fetch-trusttunnel-endpoint.sh` / `fetch-v2ray-plugin.sh` (pinned test-peer
binaries for integration tests), `tproxy-*.sh` / `verify-tproxy-*.sh`
(runtime transparent-proxy helpers, functional capability).

### Self-owning strip list

Scan of the imported tree found no sponsor/donation/affiliate/referral
material, no telemetry/analytics/crash-reporting endpoints, and no
self-update check. Stripped/repointed:

- `homepage` (upstream docs/promotion site `meow-rs.github.io`) and
  `repository` (`meow-rs/meow-rs`) in the workspace `Cargo.toml` and in
  `crates/meow-anytls`, `crates/meow-lwip`, `crates/meow-wireguard`
  `Cargo.toml`: both now point at `angelacoke/AngelaNexus`.
  `crates/meow-common/tests/crate_publish_metadata_test.rs` expectations
  updated to match.
- shields.io badges (crates.io/docs.rs/download counters for the upstream
  `lwip` crate) removed from `crates/meow-lwip/README.md`.
- `scripts/README.md`: `release/` row removed; links to the non-imported
  upstream `docs/` guides replaced with plain references.

Retained as functional defaults (not promotion; user-overridable in
config, flagged for later Nexus policy): health-check default
`https://www.gstatic.com/generate_204`; geodata default URLs
(MetaCubeX `meta-rules-dat` mmdb/geosite, P3TERX GeoLite2-ASN) in
`crates/meow-config/src/geodata.rs` — to be repointed at project-owned
geo distribution when that lands. `external-ui` download fetches only a
user-configured URL. Source comments citing upstream issues/references
(e.g. `madeye/meow-rs#974` in config validation) retained as attribution.
`crates/meow-cli/skills/meow-cli/SKILL.md` retained: it is a user-facing
product feature embedded in the `meow-cli` binary, not upstream
development instructions.

Workspace version stays at the base version (0.31.3) until Nexus kernel
versioning supersedes it; crate names keep the `meow-*` base namespace
for this import batch and are renamed as modules are absorbed.
