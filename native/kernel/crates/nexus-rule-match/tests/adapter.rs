//! Differential test: the adapter layer vs the current meow-rules
//! engine (`parse_rule` + linear `match_metadata` scan — the same
//! first-hit semantics `meow-tunnel::match_engine::match_rules`
//! implements with its domain trie on top).
//!
//! Scope is the rule subset both engines evaluate identically without
//! geo data or target probing: DOMAIN / DOMAIN-SUFFIX /
//! DOMAIN-KEYWORD / IP-CIDR / SRC-IP-CIDR / DST-PORT / SRC-PORT /
//! NETWORK / PROCESS-NAME / AND / OR / NOT / MATCH. Known divergences
//! (UID,0, DSCP presence, IN-TYPE WireGuard, probe continuation) are
//! documented in README.md "Semantic gaps" and deliberately not
//! asserted equal here.
//!
//! This is the first real call site pairing the two engines; the
//! hot-path switch batch widens it to the full corpus + shadow mode
//! (see README.md "Hot-path switch plan").

use std::net::IpAddr;

use meow_common::{Metadata, Network, Rule, RuleMatchHelper};
use nexus_rule_match::adapter::{ConnMeta, KernelRuleEngine};
use nexus_rule_match::LoadOptions;

const LINES: &[&str] = &[
    "DOMAIN,exact.example.com,T0",
    "DOMAIN-SUFFIX,example.com,T1",
    "DOMAIN-KEYWORD,tracker,T2",
    "IP-CIDR,10.0.0.0/8,T3",
    "SRC-IP-CIDR,192.168.0.0/16,T4",
    "DST-PORT,8443,T5",
    "SRC-PORT,50000-50100,T6",
    "NETWORK,UDP,T7",
    "PROCESS-NAME,curl,T8",
    "AND,((DOMAIN-SUFFIX,internal.example.org),(DST-PORT,443)),T9",
    "OR,((DOMAIN,a.example.net),(DOMAIN,b.example.net)),T10",
    "NOT,((DOMAIN-SUFFIX,blocked.example.net)),T11",
    "MATCH,T12",
];

struct Case {
    host: &'static str,
    dst_ip: Option<&'static str>,
    src_ip: Option<&'static str>,
    dst_port: u16,
    src_port: u16,
    process: &'static str,
    udp: bool,
}

const CASES: &[Case] = &[
    // Exact domain beats suffix (first hit, not most specific).
    Case { host: "exact.example.com", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "www.example.com", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "cdn.tracker.io", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "plain.org", dst_ip: Some("10.1.2.3"), src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "plain.org", dst_ip: Some("8.8.8.8"), src_ip: Some("192.168.1.9"), dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "plain.org", dst_ip: Some("8.8.8.8"), src_ip: Some("172.16.0.9"), dst_port: 8443, src_port: 40000, process: "", udp: false },
    Case { host: "plain.org", dst_ip: None, src_ip: None, dst_port: 443, src_port: 50050, process: "", udp: false },
    Case { host: "plain.org", dst_ip: None, src_ip: None, dst_port: 53, src_port: 40000, process: "", udp: true },
    Case { host: "plain.org", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "curl", udp: false },
    Case { host: "svc.internal.example.org", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "svc.internal.example.org", dst_ip: None, src_ip: None, dst_port: 80, src_port: 40000, process: "", udp: false },
    Case { host: "a.example.net", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "b.example.net", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    // NOT leg: host outside blocked suffix hits T11 before MATCH.
    Case { host: "elsewhere.example.net", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    Case { host: "x.blocked.example.net", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    // Case-insensitive host matching on both engines.
    Case { host: "WWW.EXAMPLE.COM", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
    // Suffix must not match a lookalike registrable domain.
    Case { host: "notexample.com", dst_ip: None, src_ip: None, dst_port: 443, src_port: 40000, process: "", udp: false },
];

fn ip(s: Option<&str>) -> Option<IpAddr> {
    s.map(|t| t.parse().expect("test ip"))
}

#[test]
fn adapter_matches_meow_rules_first_hit() {
    let owned: Vec<String> = LINES.iter().map(|s| s.to_string()).collect();
    let engine = KernelRuleEngine::load(&owned, &LoadOptions::default()).expect("nexus load");

    let ctx = meow_rules::ParserContext::default();
    let rules: Vec<Box<dyn Rule>> = LINES
        .iter()
        .map(|l| meow_rules::parse_rule(l, &ctx).unwrap_or_else(|e| panic!("meow parse {l}: {e}")))
        .collect();
    let helper = RuleMatchHelper;

    for (i, case) in CASES.iter().enumerate() {
        let meta = Metadata {
            network: if case.udp { Network::Udp } else { Network::Tcp },
            host: case.host.into(),
            dst_ip: ip(case.dst_ip),
            src_ip: ip(case.src_ip),
            dst_port: case.dst_port,
            src_port: case.src_port,
            process: case.process.into(),
            ..Default::default()
        };
        let meow_hit = rules
            .iter()
            .enumerate()
            .find(|(_, r)| r.match_metadata(&meta, &helper))
            .map(|(idx, r)| (idx, r.adapter().to_string()));

        let conn = ConnMeta {
            host: case.host,
            dst_ip: ip(case.dst_ip),
            src_ip: ip(case.src_ip),
            dst_port: case.dst_port,
            src_port: case.src_port,
            process: case.process,
            udp: case.udp,
            ..Default::default()
        };
        let nexus_hit = engine
            .first_match(&conn)
            .map(|m| (m.index, m.target.to_string()));

        assert_eq!(
            nexus_hit, meow_hit,
            "case {i} host={} dst={:?} src={:?} dport={} sport={} proc={} udp={}",
            case.host, case.dst_ip, case.src_ip, case.dst_port, case.src_port, case.process,
            case.udp
        );
    }
    eprintln!(
        "adapter differential: {} cases, 0 mismatches vs meow-rules",
        CASES.len()
    );
}
