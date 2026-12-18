//! Shadow-mode integration tests: script stage + dual-engine rule
//! differential over synthetic configs (generic identifiers only).

use nexus_pipeline::{run_shadow, Probe, RuleEngineStage, ScriptStage, ShadowOptions};

fn probe(host: &str) -> Probe {
    Probe {
        host: host.to_string(),
        dst_port: 443,
        ..Default::default()
    }
}

const PLAIN: &str = r#"
proxies:
  - name: "🇯🇵 Tokyo 01"
    type: vless
    server: example.com
    port: 443
    uuid: 00000000-0000-4000-8000-000000000001
proxy-groups:
  - name: PROXY
    type: select
    proxies: ["🇯🇵 Tokyo 01", DIRECT]
rules:
  - DOMAIN-SUFFIX,example.com,DIRECT
  - DOMAIN-KEYWORD,tracker,REJECT
  - MATCH,PROXY
"#;

#[test]
fn plain_config_shadow_agrees() {
    let options = ShadowOptions {
        managed_script: false,
        ..Default::default()
    };
    let probes = vec![
        probe("www.example.com"),
        probe("cdn.tracker.io"),
        probe("elsewhere.example.net"),
    ];
    let report = run_shadow(PLAIN, &probes, &options).expect("shadow run");
    assert_eq!(report.script, ScriptStage::Skipped);
    assert_eq!(report.rule_engine, RuleEngineStage::Compared);
    assert_eq!(report.rule_count, 3);
    assert_eq!(report.agreements, 3);
    assert!(report.disagreements.is_empty());
    assert!(report.gate_passed());
}

#[test]
fn managed_script_stage_transforms_then_compares() {
    // Bundled managed script over a minimal airport-style config:
    // it must produce groups/providers/rules, and the shadow
    // comparison runs on that transformed config.
    let report = run_shadow(
        PLAIN,
        &[probe("www.example.com")],
        &ShadowOptions::default(),
    )
    .expect("shadow run with managed script");
    match &report.script {
        ScriptStage::Applied {
            proxies,
            groups,
            rules,
            rule_providers,
        } => {
            assert!(*proxies >= 1, "input proxy survives the script");
            assert!(*groups > 0, "managed script builds groups");
            assert!(*rules > 0, "managed script builds rules");
            assert!(*rule_providers > 0, "managed script builds providers");
        }
        other => panic!("expected script applied, got {other:?}"),
    }
    // Transformed rules reference RULE-SET providers the host has
    // not supplied payloads for: whole-set Unsupported fallback is
    // the designed outcome, explicitly reported — never a mix.
    match &report.rule_engine {
        RuleEngineStage::UnsupportedFallback { reason } => {
            assert!(!reason.is_empty());
        }
        RuleEngineStage::Compared => {
            assert!(report.disagreements.is_empty());
        }
        other => panic!("unexpected rule stage {other:?}"),
    }
}

#[test]
fn custom_script_rules_are_the_compared_rules() {
    let options = ShadowOptions {
        managed_script: false,
        custom_script: Some(
            "function main(config) { config.rules = ['DOMAIN,only.example.org,DIRECT', 'MATCH,PROXY']; return config; }"
                .to_string(),
        ),
        ..Default::default()
    };
    let probes = vec![probe("only.example.org"), probe("other.example.net")];
    let report = run_shadow(PLAIN, &probes, &options).expect("shadow run");
    assert_eq!(report.rule_count, 2);
    assert_eq!(report.agreements, 2);
    assert!(report.gate_passed());
}

#[test]
fn bad_script_fails_closed() {
    let options = ShadowOptions {
        managed_script: false,
        custom_script: Some("function main(config) { throw new Error('boom'); }".to_string()),
        ..Default::default()
    };
    let err = run_shadow(PLAIN, &[], &options).expect_err("script error must abort");
    assert!(err.to_string().contains("fail-closed"));
}

#[test]
fn unsupported_rule_set_reports_fallback_not_mix() {
    let config = r#"
proxies: []
rules:
  - RULE-SET,not-supplied,PROXY
  - MATCH,DIRECT
"#;
    let options = ShadowOptions {
        managed_script: false,
        ..Default::default()
    };
    let report = run_shadow(config, &[probe("www.example.com")], &options).expect("shadow run");
    assert!(matches!(
        report.rule_engine,
        RuleEngineStage::UnsupportedFallback { .. }
    ));
    assert!(!report.gate_passed());
    assert_eq!(report.agreements, 0);
}

#[test]
fn no_rules_is_explicit() {
    let options = ShadowOptions {
        managed_script: false,
        ..Default::default()
    };
    let report = run_shadow("proxies: []\n", &[], &options).expect("shadow run");
    assert_eq!(report.rule_engine, RuleEngineStage::NoRules);
    assert_eq!(report.rule_count, 0);
}

#[test]
fn empty_probe_set_never_passes_gate() {
    // A valid rule set with zero probes reaches Compared with no
    // disagreements, but nothing was evaluated: gate stays closed.
    let options = ShadowOptions {
        managed_script: false,
        ..Default::default()
    };
    let report = run_shadow(PLAIN, &[], &options).expect("shadow run");
    assert_eq!(report.rule_engine, RuleEngineStage::Compared);
    assert_eq!(report.probes, 0);
    assert!(report.disagreements.is_empty());
    assert!(!report.gate_passed());
}

#[test]
fn supplied_provider_is_compared_on_both_engines() {
    // Host-supplied RULE-SET provider: the Nexus engine loads it
    // from load_options, and the legacy parser must receive the
    // equivalent set instead of rejecting the line as unknown
    // (which used to surface as Invalid and block the comparison).
    use nexus_rule_match::{LoadOptions, ProviderBehavior, ProviderSpec};
    let config = r#"
proxies: []
rules:
  - RULE-SET,supplied,PROXY
  - MATCH,DIRECT
"#;
    let options = ShadowOptions {
        managed_script: false,
        load_options: LoadOptions {
            providers: vec![(
                "supplied".to_string(),
                ProviderSpec {
                    behavior: ProviderBehavior::Domain,
                    payload: vec!["+.example.com".to_string()],
                },
            )],
            ..Default::default()
        },
        ..Default::default()
    };
    let probes = vec![probe("www.example.com"), probe("other.example.net")];
    let report = run_shadow(config, &probes, &options).expect("shadow run");
    assert_eq!(report.rule_engine, RuleEngineStage::Compared);
    assert_eq!(report.agreements, 2);
    assert!(report.disagreements.is_empty());
    assert!(report.gate_passed());
}

#[cfg(target_os = "linux")]
#[test]
fn uid_zero_probe_surfaces_engine_disagreement() {
    // UID,0 with a uid-0 probe is a known deliberate divergence:
    // Nexus (mihomo semantics) never matches UID,0, legacy
    // meow-rules matches Some(0). The probe must carry the UID
    // through to both engines so the shadow run reports the
    // disagreement instead of hiding it behind a default.
    let config = r#"
proxies: []
rules:
  - UID,0,PROXY
  - UID,1000,DIRECT
  - MATCH,REJECT
"#;
    let options = ShadowOptions {
        managed_script: false,
        ..Default::default()
    };
    let probes = vec![
        Probe {
            uid: Some(0),
            ..probe("www.example.com")
        },
        Probe {
            uid: Some(1000),
            ..probe("www.example.com")
        },
        probe("www.example.com"),
    ];
    let report = run_shadow(config, &probes, &options).expect("shadow run");
    assert_eq!(report.rule_engine, RuleEngineStage::Compared);
    assert_eq!(report.agreements, 2, "uid 1000 and unknown uid agree");
    assert_eq!(report.disagreements.len(), 1);
    let d = &report.disagreements[0];
    assert_eq!(d.probe_index, 0);
    assert_eq!(d.legacy, Some((0, "PROXY".to_string())));
    assert_eq!(d.nexus, Some((2, "REJECT".to_string())));
    assert!(!report.gate_passed());
}

#[test]
fn non_string_rule_entry_is_invalid_not_dropped() {
    // A non-string entry in rules: must not be silently filtered
    // (both engines would then compare a subset and could pass).
    let config = r#"
proxies: []
rules:
  - DOMAIN-SUFFIX,example.com,DIRECT
  - 42
  - MATCH,PROXY
"#;
    let options = ShadowOptions {
        managed_script: false,
        ..Default::default()
    };
    let report = run_shadow(config, &[probe("www.example.com")], &options).expect("shadow run");
    match &report.rule_engine {
        RuleEngineStage::Invalid { reason } => {
            assert!(
                reason.contains("rules[1]"),
                "reason names the entry: {reason}"
            );
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
    assert_eq!(report.rule_count, 3);
    assert_eq!(report.agreements, 0);
    assert!(!report.gate_passed());
}

#[test]
fn geo_rules_compare_same_source_when_data_dir_supplied() {
    // Real GeoIP.dat/GeoSite.dat are host-supplied (not in repo);
    // set NEXUS_GEO_DATA_DIR to run. Without it, GEOIP must surface
    // as Invalid (legacy supply failure), never a silent empty-geo
    // comparison.
    let yaml = "rules:\n  - GEOSITE,cn,DIRECT\n  - GEOIP,CN,DIRECT,no-resolve\n  - GEOIP,lan,DIRECT,no-resolve\n  - MATCH,PROXY\n";
    let probes = vec![
        Probe { host: "www.example.cn".into(), dst_ip: Some("114.114.114.114".parse().unwrap()), ..Default::default() },
        Probe { host: "elsewhere.example.net".into(), dst_ip: Some("8.8.8.8".parse().unwrap()), ..Default::default() },
        Probe { host: "nas.local".into(), dst_ip: Some("192.168.1.10".parse().unwrap()), ..Default::default() },
    ];
    let mut options = ShadowOptions { managed_script: false, ..Default::default() };
    match std::env::var("NEXUS_GEO_DATA_DIR") {
        Ok(dir) => {
            options.load_options.data_dir = dir.into();
            let report = run_shadow(yaml, &probes, &options).expect("shadow run");
            assert_eq!(report.rule_engine, RuleEngineStage::Compared, "{report:?}");
            assert!(report.disagreements.is_empty(), "{report:?}");
            assert!(report.gate_passed());
        }
        Err(_) => {
            let report = run_shadow(yaml, &probes, &options).expect("shadow run");
            assert!(matches!(report.rule_engine, RuleEngineStage::Invalid { .. } | RuleEngineStage::UnsupportedFallback { .. }), "{report:?}");
            assert!(!report.gate_passed());
        }
    }
}
