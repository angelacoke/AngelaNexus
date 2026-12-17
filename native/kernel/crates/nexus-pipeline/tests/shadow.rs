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
