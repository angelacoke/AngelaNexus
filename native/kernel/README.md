# Unified Kernel (native/kernel)

AngelaNexus unified Rust kernel: one kernel with the combined capabilities of
mihomo, sing-box and Xray, replacing the three parallel drivers. The proxy
layer is the path; AI platform access is the goal.

## Base and attribution

The kernel base is self-owned from **meow-rs** (https://github.com/meow-rs/meow-rs),
MIT licensed, Copyright (c) 2026 Max Lv and contributors. The MIT copyright
and permission notices are retained in `UPSTREAM.md` and in the imported
source files. AngelaNexus as a whole is distributed under GPL-3.0; MIT code
is compatible with that distribution.

Self-owning rules: upstream promotion/referral material is stripped, all
usable capability is retained, maintenance is decoupled from upstream
(upstream changes are evaluated and absorbed selectively, never auto-synced).

## Layout (target)

- `crates/` — kernel crates imported from the meow-rs base in batches,
  renamed under the Nexus kernel namespace as they are absorbed.
- Rule matching is reserved for the project's own proven module
  (angelaclash-core `rule-match`, GPL-3.0): the base's rule engine is
  replaced behind the same routing interface, with differential tests
  against the base engine before the swap.
- TUIC is absent from the base and is added as a new outbound module
  (shoes, MIT, as module donor/reference).
- sing-box JSON and Xray JSON config parsing, the Nexus control API and
  capability registry, and the AI platform layer are project-written.

## Status

Base imported 2026-12-17 (pinned 8d80e2a / v0.31.3): all 17 crates plus
workspace manifests, tests and helper scripts; see `UPSTREAM.md` for the
import record and strip list. Build-verified in place with a desktop
loopback chain (SOCKS5 -> Shadowsocks -> local HTTP) before pushing.
Crate names keep the `meow-*` base namespace in this batch.
