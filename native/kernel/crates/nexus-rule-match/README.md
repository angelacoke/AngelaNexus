# nexus-rule-match

Rule matching engine for the Nexus unified kernel: mihomo-compatible
semantics (same rule types, same first-hit priority, same edge
cases), indexed instead of linear-scanning, correctness defined by
golden-corpus differential tests against the real mihomo engine.

## Provenance and license

- Migrated 2026-12-17 from **angelaclash-core** `crates/rule-match`
  (package `angelaclash-rule-match` 0.1.0), the project's own Rust
  rule-matching module, as the first module absorbed into the
  meow-rs-based unified kernel. Source layout is unchanged
  (`lib.rs` / `corpus.rs` / `mmdb.rs` / `ffi.rs` / `include/` /
  `tests/`), plus the new kernel adapter layer (`src/adapter.rs`,
  `tests/adapter.rs`) added in the migration batch.
- License: **GPL-3.0-only** (declared in this crate's `Cargo.toml`,
  deliberately not the workspace license). The kernel base is
  meow-rs (MIT, notices retained in `../../UPSTREAM.md` and
  `../../LICENSE`); Nexus as a whole is open-source GPL-3.0, and the
  combined work is distributed under GPL-3.0.
- No private data, endpoints, or credentials are baked in: geo data,
  sub-rule sets, and rule providers are supplied by the host at load
  time (`LoadOptions`); the engine itself fetches nothing.

## Interface

Two levels:

1. **Engine** (`nexus_rule_match::RuleSet`): `RuleSet::load(&[String],
   &LoadOptions)` once, then `match_query(&Query) -> Option<Match>`
   (first-hit index + target). This is the migrated angelaclash-core
   API, unchanged except `Query.dscp`/`Query.uid` are now
   `Option<u8>`/`Option<u32>` (see "Semantic gaps").
2. **Kernel adapter** (`nexus_rule_match::adapter`): the shape the
   kernel hot path will call — `KernelRuleEngine::load(rule_lines,
   &LoadOptions)`, then `first_match(&ConnMeta)` /
   `match_with_probe(&ConnMeta, probe)`. `ConnMeta` mirrors the
   `meow_common::Metadata` fields rule matching reads, with plain
   types so this crate depends on nothing else in the kernel.

The C ABI (`src/ffi.rs`, `include/angelaclash_rule_match.h`,
`acrm_*` symbols) is retained as-is for later FFI embedding; symbol
and header names still carry the angelaclash-core origin and are
renamed only with a deliberate ABI decision, not silently.

### Whole-set Unsupported fallback

Anything the engine cannot evaluate with exact mihomo semantics
fails loading with `LoadErrorKind::Unsupported` (unknown rule type,
regexp2-only regex constructs, MRS provider payloads, unsupplied
`RULE-SET`/`SUB-RULE`, missing geo data, ...). The host contract is
**whole-set fallback**: on `Unsupported`, run the legacy
`meow-rules` engine for the entire rule set. Never mix engines
per-rule, never approximate. `LoadErrorKind::Invalid` is a malformed
rule set (mihomo would reject it too) — a config error, not a
fallback trigger.

## Current call surface (what this replaces, eventually)

Today: `meow-config::rule_parser` parses each line via
`meow_rules::parse_rule` / `parse_rule_with_rule_sets` into
`Vec<Box<dyn Rule>>`; `meow-tunnel::match_engine::match_rules` and
the compiled IR (`meow-tunnel::rule_ir::CompiledRuleSet`) scan that
vector per connection with domain-trie pruning, target probing
(`TargetCheck`), lazy DNS/process enrichment, and a disabled-rule
mask. `meow-api` dry-parses single lines for config validation;
`meow-app` / `meow-listener` consume the parsed vector.

This batch does **not** touch that hot path. The one real call
pairing the engines is the differential test
(`tests/adapter.rs`, dev-dependency only): same rule lines and
connection metadata through both engines, first-hit index + target
must agree on the subset both evaluate identically.

## Semantic gaps vs the meow hot path (explicit, by design)

- **Probe continuation**: meow resumes scanning when a matched
  target is `Missing`/`Pass`. This engine returns first hit only;
  `match_with_probe` reports `ProbeOutcome::NeedsFallback` and the
  caller runs the legacy scan for that connection. Resuming needs a
  "first hit after index N" index query that does not exist yet.
- **Disabled rules**: no per-index mask (meow IR `build_masked`).
  Rule sets with disabled rules stay on the legacy engine until
  mask support lands.
- **Lazy enrichment**: only conservative whole-set hints
  (`may_need_dst_ip` / `may_need_process`), not meow's
  demand-driven resolve/find-process re-runs.
- **`UID,0`**: never matches here (mihomo semantics,
  golden-verified); meow-rules matches `uid == Some(0)`. Switching
  aligns to mihomo — decide explicitly in the switch batch.
- **DSCP presence**: `dscp: None` never matches, `Some(0)` matches
  `DSCP,0` — aligned with `Metadata.dscp: Option<u8>`. (Migration
  change: the angelaclash-core `Query.dscp: u8` defaulted to 0 and
  would have matched `DSCP,0` for every non-TProxy connection. The
  FFI JSON path treats an absent `dscp`/`uid` key as `None`; the C
  struct ABI is unchanged and always `Some`.)
- **Inbound types**: `adapter::in_type_from_meow_name` maps meow
  `ConnType` names; `WireGuard` has no mihomo equivalent (`None` →
  fallback for `IN-TYPE` correctness), and `Snell`/`Trojan`/`Mieru`/
  `Sudoku`/`TrustTunnel`/`ShadowQuic` exist here but not in meow's
  `ConnType` yet.
- **Regex dialect**: Rust `regex` (RE2 flavour); regexp2-only
  constructs are `Unsupported` at load (whole-set fallback), never
  approximated. Meow-rules uses `fancy-regex` for some patterns, so
  a set the legacy engine accepts may still fall back here — safe
  direction, measured in shadow mode before switching.

## Verification

```sh
# Differential golden corpus (needs geo data dir with
# GeoSite.dat / GeoIP.dat / ASN.mmdb; without it the geo corpora
# skip loudly and only the Unsupported-contract test runs):
ACRM_DATA_DIR=/path/to/geo cargo test -p nexus-rule-match --offline

# Adapter vs meow-rules differential (no geo data needed):
cargo test -p nexus-rule-match --offline --test adapter
```

Corpus: `tests/corpus/correctness-golden.json` (2346 queries) and
`correctness2-golden.json` (74 queries), generated against the real
mihomo Go engine (see `tests/corpus/gen_*.py`); geo data versions
were pinned by hash in angelaclash-core
`docs/evidence/data-hashes.txt`. If the data files are newer than
the pin, geo-boundary queries can legitimately drift — a mismatch
then indicts the data version first, the engine second; re-pin by
regenerating the corpus, never by editing expected values.

## Hot-path switch plan (next batch, not this one)

1. **Shadow mode in meow-tunnel**: behind a config flag (default
   off), load `KernelRuleEngine` alongside the legacy vector at
   config load; per connection, classify with both, return the
   legacy verdict, log/count disagreements (index, target, rule
   line) with the usual redaction. `Unsupported` at load = shadow
   off for that set, counted by reason.
2. **Close the gaps shadow mode exposes**, in order: probe
   continuation (`NeedsFallback` rate; implement first-hit-after-N
   or accept legacy fallback for missing/pass targets), disabled
   mask, enrichment demand parity, `WireGuard` IN-TYPE decision,
   `UID,0` decision.
3. **Acceptance gates before the flag defaults on**:
   - golden corpus: 0 mismatches on pinned geo data;
   - adapter differential widened to the full rule-type matrix both
     engines support, 0 mismatches;
   - shadow mode on real configs: 0 unexplained disagreements over
     an agreed soak window, `Unsupported` fallback rate reported;
   - performance: p50/p99 match latency and resident memory vs the
     IR engine on the bench corpus (38k rules) — no regression
     beyond an agreed margin, measured, not asserted;
   - loopback + config-reload regression suites green with the flag
     on; flag-off path byte-identical behaviour.
4. **Cutover**: flag default on, legacy vector kept one release as
   the `Unsupported`/`NeedsFallback` path, then `meow-rules`
   callers (`meow-config`, `meow-api` dry-parse, `meow-app`,
   `meow-listener`) migrate or retire per remaining use.
