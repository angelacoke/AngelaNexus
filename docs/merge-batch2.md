# Merge batch 2: managed script engine, auto-select, true-chain invariants

Second batch of the AngelaClash -> AngelaNexus merge (batch 1 landed in
PR #141). Three items, plus the two red non-required checks from PR #141.

## Red checks from PR #141 (fixed)

`test` and `discover-verify-propose` failed for the same reason: the root
`npm test` ran bare `node --test`, whose discovery swept in the vendored
kernel's `native/kernel/tests/luci_*_test.cjs`. Those tests read the
OpenWrt LuCI tree, which was deliberately not imported with the kernel
base, so 27 tests failed with ENOENT. The root test script now scopes
discovery to the project's own suites (`test/*.test.js`,
`src/**/*.test.js`); vendored kernel JS tests are excluded from the root
suite (they belong to the kernel's own test surface, if/when the LuCI
tree is ever imported).

## Managed script engine (`nexus-script` crate)

`native/kernel/crates/nexus-script` runs the HiClash managed override
script (`assets/managed.js`, MIT, source recorded in
`assets/managed.meta.json`) on QuickJS via `rquickjs`, chosen over Boa
by measurement: ~5x smaller release binary, ~14 vs ~139 dependency
packages, ~5x faster on the managed script, and native interrupt/heap
limits that Boa's public API lacks.

Contract: no host functions (no network, no filesystem, no timers),
5s timeout, 64MiB heap cap, fail-closed — any script error returns an
explicit `ScriptError`, never a silently-unmodified config. Input and
output are JSON values (YAML in/out also provided); emoji node names
round-trip as standard UTF-8.

Not yet wired into the import pipeline; that integration is the next
step, along with Android cross-compile verification of the QuickJS C
build.

## Auto-select groups + control API (verified present)

The kernel base already carries the semantics batch 2 required, so this
batch verifies rather than re-implements:

- `url-test` groups pick the lowest-delay alive member, keep the
  incumbent until a challenger beats it by `tolerance`, re-pick when
  the incumbent dies, and treat unprobed (0ms) as unknown, not best
  (`crates/meow-proxy/src/group/urltest.rs`, unit-tested).
- A manual user pin overrides the fastest pick and is not overwritten
  by automatic re-selection; clearing the pin returns to automatic
  (`user_pin_overrides_fastest_and_can_be_cleared`).
- Control API exposes group state and selection: `GET /proxies`,
  `GET /group`, `GET /group/{name}`, `PUT /proxies/{name}` (select /
  pin), `DELETE /proxies/{name}` (unfix), delay probes under
  `/proxies/{name}/delay` and `/group/{name}/delay`
  (`crates/meow-api/src/routes.rs`).

## True-chain invariants (now tested)

A configured chain (entry -> exit -> target) must not shortcut:

1. Dead entry fails the whole chain — no bypass around it to the exit
   or to direct.
2. The exit decides egress — the entry is only ever asked to reach the
   exit's server; the final target is handed to the exit.
3. An IPv6-only exit reaching an IPv4 target without its own NAT64
   fails honestly — no fallback through the entry or direct, which
   would silently change the egress identity.

These are locked in as `chain_invariant_*` tests in
`crates/meow-proxy/src/group/dialer_proxy.rs` with recording entry/exit
mocks. The kernel has no NAT64 translation of its own, so case 3 is
the honest-failure path by construction; exit-owned NAT64 remains a
deployment property of the exit, not something the chain invents.
