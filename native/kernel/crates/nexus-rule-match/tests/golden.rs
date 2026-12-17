//! Differential tests against golden corpora produced by the real
//! mihomo rule engine (Go harness). See tests/corpus/gen_corpus.py and
//! gen_correctness2.py for generation; data files (GeoSite.dat,
//! GeoIP.dat, ASN.mmdb) are pinned by hash in
//! angelaclash-core docs/evidence/data-hashes.txt (see README.md) and located via ACRM_DATA_DIR.
//! Without the data dir the geo-dependent corpora are skipped loudly.

use std::path::PathBuf;

use nexus_rule_match::corpus::parse_corpus;
use nexus_rule_match::{LoadOptions, RuleSet};

fn data_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("ACRM_DATA_DIR").map(PathBuf::from)?;
    if dir.join("GeoSite.dat").exists() && dir.join("GeoIP.dat").exists() {
        Some(dir)
    } else {
        None
    }
}

fn run_corpus(name: &str, needs_geo: bool) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus")
        .join(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let corpus = parse_corpus(&bytes).expect("parse corpus");
    assert_eq!(corpus.queries.len(), corpus.expected.len(), "{name}");
    let opts = match data_dir() {
        Some(dir) => corpus.load_options(dir),
        None if needs_geo => {
            eprintln!(
                "SKIP {name}: ACRM_DATA_DIR not set or missing GeoSite.dat/GeoIP.dat \
                 (golden data pinned in angelaclash-core docs/evidence/data-hashes.txt (see README.md))"
            );
            return;
        }
        None => corpus.load_options(PathBuf::from(".")),
    };
    let set = RuleSet::load(&corpus.rules(), &opts)
        .unwrap_or_else(|e| panic!("{name}: load failed: {e}"));
    let mut mismatches = Vec::new();
    for (i, q) in corpus.queries.iter().enumerate() {
        let got = set.match_query(&q.to_query(&corpus));
        let got_idx = got.as_ref().map(|m| m.index as i32).unwrap_or(-1);
        let got_target = got.as_ref().map(|m| m.target).unwrap_or("");
        let want_idx = corpus.expected[i];
        let want_target = corpus
            .expected_targets
            .get(i)
            .map(|s| s.as_str())
            .unwrap_or("");
        if got_idx != want_idx || (!corpus.expected_targets.is_empty() && got_target != want_target)
        {
            mismatches.push(format!(
                "query {i}: got ({got_idx}, {got_target:?}) want ({want_idx}, {want_target:?})"
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "{name}: {} mismatches:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    eprintln!(
        "{name}: {} queries, 0 mismatches (warnings: {:?})",
        corpus.queries.len(),
        set.warnings()
    );
}

#[test]
fn correctness_golden() {
    run_corpus("correctness-golden.json", true);
}

#[test]
fn correctness2_golden() {
    // Needs ASN.mmdb in the data dir as well (IP-ASN rules).
    if let Some(dir) = data_dir() {
        if !dir.join("ASN.mmdb").exists() {
            eprintln!("SKIP correctness2: ASN.mmdb missing in ACRM_DATA_DIR");
            return;
        }
    }
    run_corpus("correctness2-golden.json", true);
}

#[test]
fn unsupported_constructs_fail_load() {
    let opts = LoadOptions::default();
    // regexp2 lookahead: must be Unsupported (whole-set Go fallback),
    // never silently approximated.
    let err = RuleSet::load(
        &["DOMAIN-REGEX,^(?=api)example\\.com$,X".to_string()],
        &opts,
    )
    .unwrap_err();
    assert!(err.is_unsupported(), "lookahead: {err}");
    // backreference
    let err = RuleSet::load(
        &["DOMAIN-REGEX,(a+)\\1\\.example\\.com,X".to_string()],
        &opts,
    )
    .unwrap_err();
    assert!(err.is_unsupported(), "backreference: {err}");
    // unknown rule type
    let err = RuleSet::load(&["NOPE-TYPE,whatever,X".to_string()], &opts).unwrap_err();
    assert!(err.is_unsupported(), "unknown type: {err}");
    // RULE-SET with provider not supplied by host
    let err = RuleSet::load(&["RULE-SET,missing,X".to_string()], &opts).unwrap_err();
    assert!(err.is_unsupported(), "missing provider: {err}");
    // SUB-RULE with set not supplied by host
    let err = RuleSet::load(
        &["SUB-RULE,(DOMAIN,example.com),missing".to_string()],
        &opts,
    )
    .unwrap_err();
    assert!(err.is_unsupported(), "missing sub-rule set: {err}");
    // invalid config stays Invalid, distinct from Unsupported
    let err = RuleSet::load(&["DSCP,64,X".to_string()], &opts).unwrap_err();
    assert!(!err.is_unsupported(), "dscp range: {err}");
}
