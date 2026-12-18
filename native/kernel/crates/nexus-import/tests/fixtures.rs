//! 18 格式夹具金标准：manifest 期望节点数/协议全过，未知字段明示。

use std::path::PathBuf;

use nexus_import::{parse_subscription, to_mihomo_config};
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../test/fixtures/import-formats")
}

#[test]
fn all_18_fixtures_parse() {
    let dir = fixtures_dir();
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
    let formats = manifest["formats"].as_array().unwrap();
    assert_eq!(formats.len(), 18);
    for entry in formats {
        let file = entry["file"].as_str().unwrap();
        let id = entry["id"].as_str().unwrap();
        let text = std::fs::read_to_string(dir.join(file)).unwrap();
        let result =
            parse_subscription(&text).unwrap_or_else(|e| panic!("{id} ({file}) failed: {e}"));
        assert_eq!(
            result.nodes.len(),
            entry["expectedNodes"].as_u64().unwrap() as usize,
            "{id} node count"
        );
        let protocols: Vec<&str> = result.nodes.iter().map(|n| n.protocol.as_str()).collect();
        let expected: Vec<&str> = entry["protocols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        assert_eq!(protocols, expected, "{id} protocols");
        for node in &result.nodes {
            assert!(!node.name.is_empty(), "{id} name");
            assert!(!node.server.is_empty(), "{id} server");
            assert!(node.port > 0, "{id} port");
            assert_eq!(node.fields["name"].as_str().unwrap(), node.name);
        }
    }
}

#[test]
fn clash_unknown_field_is_explicit() {
    let text = std::fs::read_to_string(fixtures_dir().join("18-clash.yaml")).unwrap();
    let result = parse_subscription(&text).unwrap();
    assert_eq!(result.format, "clashyaml");
    assert!(result
        .diagnostics
        .iter()
        .any(|d| d.field == "x-example-unknown-field"));
    let vless = result.nodes.iter().find(|n| n.protocol == "vless").unwrap();
    assert_eq!(
        vless.fields["extensions"]["x-example-unknown-field"],
        "keep-me-visible"
    );
    // emoji 名原样保留，ss 归一 shadowsocks
    assert!(result.nodes[0].name.contains('🇯'));
    assert_eq!(result.nodes[0].protocol, "shadowsocks");
}

#[test]
fn generated_config_is_fail_closed() {
    let text = std::fs::read_to_string(fixtures_dir().join("01-base64.txt")).unwrap();
    let result = parse_subscription(&text).unwrap();
    assert_eq!(result.format, "base64");
    let yaml = to_mihomo_config(&result.nodes, 17890, 19090, "test-secret");
    assert!(yaml.contains("MATCH,Proxy"));
    assert!(!yaml.contains("DIRECT"), "no DIRECT fallback: {yaml}");
    assert!(yaml.contains("自动优选"));
}

#[test]
fn bare_url_and_garbage_are_explicit_errors() {
    assert!(parse_subscription("https://example.com/sub").is_err());
    assert!(parse_subscription("not a subscription at all").is_err());
    assert!(parse_subscription("").is_err());
}

#[test]
fn bad_line_does_not_sink_batch() {
    let text = "trojan://example-password@trojan.example.com:443?sni=trojan.example.com#ok\ngarbage-line\n";
    let result = parse_subscription(text).unwrap();
    assert_eq!(result.nodes.len(), 1);
    assert_eq!(result.diagnostics.len(), 1);
}
