//! Kernel adapter layer: the interface the Nexus kernel (today
//! `meow-tunnel` / `meow-config`, built on `meow-rules`'
//! `parse_rule` + `Box<dyn Rule>`) will call once the hot path switches
//! to this engine.
//!
//! Shape of the switch, in one paragraph: instead of parsing each rule
//! line into a `Box<dyn Rule>` and linear-scanning with
//! `match_metadata`, the kernel hands the whole rule-line list plus
//! [`LoadOptions`] (geo data dir, sub-rule sets, rule providers) to
//! [`KernelRuleEngine::load`] once per config load, then classifies
//! each connection with [`KernelRuleEngine::first_match`] /
//! [`KernelRuleEngine::match_with_probe`] over a [`ConnMeta`]. The
//! verdict is the first-hit rule index plus its target adapter name —
//! the same first-match-wins semantics as mihomo and as the current
//! meow scan, but indexed instead of linear.
//!
//! ## Whole-set Unsupported fallback (load-time contract)
//!
//! Anything this engine cannot evaluate with exact mihomo semantics
//! fails [`KernelRuleEngine::load`] with
//! [`LoadErrorKind::Unsupported`](crate::LoadErrorKind::Unsupported):
//! unknown rule types, regexp2-only regex constructs (lookahead,
//! backreferences, ...), MRS rule-provider payloads, a `RULE-SET` /
//! `SUB-RULE` whose provider/set the host did not supply, missing geo
//! data, and so on. The contract for the caller is whole-set fallback:
//! on `Unsupported`, keep using the legacy `meow-rules` engine for the
//! entire rule set. Never mix engines per-rule and never approximate —
//! a silently different first hit is a misroute. `Invalid` means the
//! rule set is malformed and mihomo would reject it too; surface it as
//! a config error, do not fall back.
//!
//! ## What this layer deliberately does not hide
//!
//! The current meow hot path (`meow-tunnel::match_engine::match_rules`
//! and the compiled IR in `meow-tunnel::rule_ir`) has behaviours a
//! pure first-hit engine does not reproduce by itself. They are
//! surfaced, not papered over:
//!
//! - **Target probe continuation.** Meow probes each matched target
//!   (`Usable` / `Missing` / `Pass` / `Unusable` / `Rematch`); a
//!   `Missing` or `Pass` verdict resumes the scan after that rule.
//!   This engine returns only the first hit, so
//!   [`KernelRuleEngine::match_with_probe`] reports
//!   [`ProbeOutcome::NeedsFallback`] for `Missing`/`Pass` and the
//!   caller must run the legacy scan for that connection. (Resuming
//!   inside this engine needs a "first hit after index N" query the
//!   indexes do not support yet; reloading the tail subset per skipped
//!   hit would re-read geo data and is not acceptable on a hot path.)
//! - **Disabled rules.** Meow's IR supports a per-index disabled mask
//!   (`CompiledRuleSet::build_masked`). This engine has no mask;
//!   callers must not switch a rule set with disabled rules over until
//!   mask support lands (or must filter lines before load and remap
//!   indices themselves).
//! - **Lazy enrichment.** Meow defers DNS resolution
//!   (`should_resolve_ip`) and process lookup (`should_find_process`)
//!   until a rule actually needs them, with demand-driven re-runs.
//!   [`KernelRuleEngine::may_need_dst_ip`] /
//!   [`KernelRuleEngine::may_need_process`] are conservative
//!   whole-set hints for planning enrichment up front; they are not a
//!   per-connection demand analysis.
//! - **`UID,0`.** Mihomo semantics (golden-verified here): `UID,0`
//!   never matches. Meow-rules matches `uid == Some(0)`. Switching
//!   changes that edge; it is a deliberate alignment to mihomo, listed
//!   in the README so the switch batch decides it explicitly.
//! - **Inbound types.** [`in_type_from_meow_name`] maps meow-common
//!   `ConnType` variant names onto [`InType`]; `WireGuard` has no
//!   mihomo `constant.Type` equivalent and maps to `None` (caller
//!   falls back for `IN-TYPE` correctness), and several `InType`
//!   values (`Snell`, `Trojan`, `Mieru`, `Sudoku`, `TrustTunnel`,
//!   `ShadowQuic`) have no meow `ConnType` counterpart yet.
//!
//! This module depends on nothing else in the kernel (plain field
//! types only), so `meow-tunnel` can depend on this crate without a
//! cycle and the crate stays FFI-embeddable. Field mapping from
//! `meow_common::Metadata`: `host` ← `rule_host()` (sniff host wins,
//! trailing dot trimmed — apply before filling [`ConnMeta::host`]),
//! `in_user` ← `in_user.as_deref()`, `rematch_name` ←
//! `rematch_name.as_deref()`, `udp` ← `network == Network::Udp`,
//! `dscp`/`uid` pass through as `Option` (None never matches).

use std::net::IpAddr;

use crate::{InType, LoadError, LoadOptions, Query, RuleSet};

/// Connection metadata to classify, mirroring the fields
/// `meow_common::Metadata` carries into rule matching. String fields
/// are borrowed; empty string means "not supplied" for the optional
/// name fields, matching mihomo's zero-value semantics.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConnMeta<'a> {
    /// Destination host (already sniff-resolved / trailing-dot-trimmed
    /// by the caller, i.e. `Metadata::rule_host()`).
    pub host: &'a str,
    pub dst_ip: Option<IpAddr>,
    pub src_ip: Option<IpAddr>,
    pub dst_port: u16,
    pub src_port: u16,
    pub in_port: u16,
    pub process: &'a str,
    pub process_path: &'a str,
    pub in_name: &'a str,
    /// Authenticated inbound user; `None` when auth was skipped.
    pub in_user: Option<&'a str>,
    /// `type: rematch` marker; `None` on ordinary flows.
    pub rematch_name: Option<&'a str>,
    pub in_type: InType,
    /// `None` (non-TProxy inbound) never matches any DSCP rule.
    pub dscp: Option<u8>,
    /// `None` (unknown) never matches any UID rule.
    pub uid: Option<u32>,
    pub udp: bool,
}

impl<'a> ConnMeta<'a> {
    fn to_query(&self) -> Query<'a> {
        Query {
            host: self.host,
            dst_ip: self.dst_ip,
            src_ip: self.src_ip,
            dst_port: self.dst_port,
            src_port: self.src_port,
            in_port: self.in_port,
            process: self.process,
            process_path: self.process_path,
            in_name: self.in_name,
            in_user: self.in_user.unwrap_or(""),
            rematch_name: self.rematch_name.unwrap_or(""),
            in_type: self.in_type,
            dscp: self.dscp,
            uid: self.uid,
            udp: self.udp,
        }
    }
}

/// First-hit verdict: index into the loaded rule-line list plus the
/// target adapter name. For a `SUB-RULE` hit the target is the inner
/// rule's adapter, as in mihomo (and as meow's `match_and_resolve`
/// returns).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelMatch<'a> {
    pub index: usize,
    pub target: &'a str,
}

/// Caller's classification of a matched target, mirroring
/// `meow_common::TargetCheck` so the hot-path switch is a rename, not
/// a redesign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetVerdict {
    /// Target exists and can carry the connection. Terminal.
    Usable,
    /// Target absent from the registry: meow warns and resumes the
    /// scan after this rule.
    Missing,
    /// Target is a `Pass`-typed adapter: meow silently resumes.
    Pass,
    /// Target exists but is unusable: meow warns and still returns
    /// this match. Terminal.
    Unusable,
    /// Target is a rematch control outbound: terminal for this pass,
    /// the flow re-enters matching stamped with `rematch_name`.
    Rematch,
}

/// Outcome of [`KernelRuleEngine::match_with_probe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeOutcome<'a> {
    /// Terminal match (`Usable` / `Unusable` / `Rematch` verdict).
    /// `verdict` is carried so the caller can warn on `Unusable`
    /// exactly like the legacy scan does.
    Hit {
        matched: KernelMatch<'a>,
        verdict: TargetVerdict,
    },
    /// No rule matched.
    NoMatch,
    /// First hit's target probed `Missing` or `Pass`: the legacy scan
    /// would resume after `skipped_index`. This engine cannot resume
    /// (see module docs), so the caller must classify this connection
    /// with the legacy engine instead. Never treat this as `NoMatch`.
    NeedsFallback {
        skipped_index: usize,
        skipped_target: &'a str,
        verdict: TargetVerdict,
    },
}

/// A loaded rule set ready to classify connections. Immutable after
/// load; safe to query concurrently.
pub struct KernelRuleEngine {
    set: RuleSet,
    lines: Vec<String>,
    may_need_dst_ip: bool,
    may_need_process: bool,
}

impl std::fmt::Debug for KernelRuleEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KernelRuleEngine")
            .field("rule_count", &self.lines.len())
            .finish_non_exhaustive()
    }
}

impl KernelRuleEngine {
    /// Load a whole rule set from rule-line texts (the same lines
    /// `meow-config` currently feeds to `parse_rule` one by one).
    ///
    /// On [`LoadErrorKind::Unsupported`](crate::LoadErrorKind::Unsupported)
    /// the caller keeps the legacy engine for the whole set; see the
    /// module-level fallback contract.
    pub fn load(lines: &[String], opts: &LoadOptions) -> Result<KernelRuleEngine, LoadError> {
        let set = RuleSet::load(lines, opts)?;
        // Conservative enrichment hints: scan every text that can carry
        // a leaf rule (top lines, sub-rule sets, classical providers).
        // Over-approximating is safe (enrich earlier than strictly
        // needed); under-approximating would misroute.
        let mut texts: Vec<&str> = lines.iter().map(String::as_str).collect();
        for (_, sub) in &opts.sub_rules {
            texts.extend(sub.iter().map(String::as_str));
        }
        for (_, spec) in &opts.providers {
            texts.extend(spec.payload.iter().map(String::as_str));
        }
        let may_need_dst_ip = texts.iter().any(|t| {
            let u = t.to_ascii_uppercase();
            u.contains("IP-CIDR")
                || u.contains("IP-SUFFIX")
                || u.contains("IP-ASN")
                || u.contains("GEOIP")
                || u.contains("RULE-SET")
        });
        let may_need_process = texts
            .iter()
            .any(|t| t.to_ascii_uppercase().contains("PROCESS-"));
        Ok(KernelRuleEngine {
            set,
            lines: lines.to_vec(),
            may_need_dst_ip,
            may_need_process,
        })
    }

    pub fn rule_count(&self) -> usize {
        self.lines.len()
    }

    /// Original rule line at `index` (diagnostics / API display, the
    /// role `Rule::payload` + `rule_type` play in meow).
    pub fn rule_line(&self, index: usize) -> Option<&str> {
        self.lines.get(index).map(String::as_str)
    }

    /// Non-fatal load warnings (e.g. skipped provider lines, mirroring
    /// mihomo's warn-and-skip for rule providers).
    pub fn warnings(&self) -> &[String] {
        self.set.warnings()
    }

    /// Conservative hint: some rule may inspect the destination IP, so
    /// the caller should resolve `host` before matching if it wants
    /// mihomo's resolve-then-match behaviour. Not per-connection
    /// demand analysis (see module docs).
    pub fn may_need_dst_ip(&self) -> bool {
        self.may_need_dst_ip
    }

    /// Conservative hint: some rule may inspect process name/path/uid.
    pub fn may_need_process(&self) -> bool {
        self.may_need_process
    }

    /// Classify one connection; first hit wins. Pure verdict, no
    /// target probing — use [`Self::match_with_probe`] where the
    /// caller must honour missing/pass targets.
    pub fn first_match(&self, meta: &ConnMeta) -> Option<KernelMatch<'_>> {
        self.set.match_query(&meta.to_query()).map(|m| KernelMatch {
            index: m.index as usize,
            target: m.target,
        })
    }

    /// Classify with the caller's target probe applied to the first
    /// hit, mirroring meow's `TargetProbe` contract as far as a
    /// first-hit engine can: terminal verdicts return
    /// [`ProbeOutcome::Hit`], `Missing`/`Pass` return
    /// [`ProbeOutcome::NeedsFallback`] (legacy scan for this
    /// connection), never a silently resumed or dropped match.
    pub fn match_with_probe(
        &self,
        meta: &ConnMeta,
        probe: &dyn Fn(&str) -> TargetVerdict,
    ) -> ProbeOutcome<'_> {
        match self.first_match(meta) {
            None => ProbeOutcome::NoMatch,
            Some(matched) => {
                let verdict = probe(matched.target);
                match verdict {
                    TargetVerdict::Missing | TargetVerdict::Pass => {
                        ProbeOutcome::NeedsFallback {
                            skipped_index: matched.index,
                            skipped_target: matched.target,
                            verdict,
                        }
                    }
                    TargetVerdict::Usable | TargetVerdict::Unusable | TargetVerdict::Rematch => {
                        ProbeOutcome::Hit { matched, verdict }
                    }
                }
            }
        }
    }
}

/// Map a meow-common `ConnType` variant name onto [`InType`].
///
/// `None` means "no mihomo equivalent" (today: `WireGuard` inbound):
/// a rule set containing `IN-TYPE` rules cannot be switched over for
/// such flows without deciding what those rules should see, so the
/// caller falls back instead of guessing. Unknown names also return
/// `None`.
pub fn in_type_from_meow_name(name: &str) -> Option<InType> {
    Some(match name {
        "Http" => InType::Http,
        "Https" => InType::Https,
        "Socks4" => InType::Socks4,
        "Socks5" => InType::Socks5,
        "Shadowsocks" => InType::Shadowsocks,
        "Vmess" => InType::Vmess,
        "Vless" => InType::Vless,
        "Redir" => InType::Redir,
        "TProxy" => InType::Tproxy,
        "Tun" => InType::Tun,
        "Tunnel" => InType::Tunnel,
        "Tuic" => InType::Tuic,
        "Hysteria2" => InType::Hysteria2,
        "Inner" => InType::Inner,
        "Anytls" => InType::AnyTls,
        // "WireGuard" deliberately unmapped: no mihomo constant.Type.
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(lines: &[&str]) -> KernelRuleEngine {
        let owned: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        KernelRuleEngine::load(&owned, &LoadOptions::default()).expect("load")
    }

    #[test]
    fn first_hit_index_and_target() {
        let e = engine(&[
            "DOMAIN-SUFFIX,example.com,PROXY",
            "DOMAIN,example.com,DIRECT",
            "MATCH,FINAL",
        ]);
        let m = e
            .first_match(&ConnMeta {
                host: "www.example.com",
                ..Default::default()
            })
            .expect("hit");
        assert_eq!(m, KernelMatch { index: 0, target: "PROXY" });
        let m = e
            .first_match(&ConnMeta {
                host: "other.org",
                ..Default::default()
            })
            .expect("hit");
        assert_eq!(m, KernelMatch { index: 2, target: "FINAL" });
    }

    #[test]
    fn unsupported_is_whole_set_error() {
        let owned = vec![
            "DOMAIN,example.com,DIRECT".to_string(),
            "DOMAIN-REGEX,^(?=api)example\\.com$,X".to_string(),
        ];
        let err = KernelRuleEngine::load(&owned, &LoadOptions::default()).unwrap_err();
        assert!(err.is_unsupported(), "{err}");
    }

    #[test]
    fn probe_missing_needs_fallback_not_no_match() {
        let e = engine(&["DOMAIN,example.com,GONE", "MATCH,DIRECT"]);
        let meta = ConnMeta {
            host: "example.com",
            ..Default::default()
        };
        match e.match_with_probe(&meta, &|t| {
            if t == "GONE" {
                TargetVerdict::Missing
            } else {
                TargetVerdict::Usable
            }
        }) {
            ProbeOutcome::NeedsFallback {
                skipped_index,
                skipped_target,
                verdict,
            } => {
                assert_eq!(skipped_index, 0);
                assert_eq!(skipped_target, "GONE");
                assert_eq!(verdict, TargetVerdict::Missing);
            }
            other => panic!("expected NeedsFallback, got {other:?}"),
        }
        // Usable probe is terminal with the same first hit.
        match e.match_with_probe(&meta, &|_| TargetVerdict::Usable) {
            ProbeOutcome::Hit { matched, .. } => assert_eq!(matched.target, "GONE"),
            other => panic!("expected Hit, got {other:?}"),
        }
    }

    #[test]
    fn dscp_none_never_matches_but_some_zero_does() {
        let e = engine(&["DSCP,0,ZERO", "MATCH,DIRECT"]);
        let none = e.first_match(&ConnMeta::default()).expect("hit");
        assert_eq!(none.target, "DIRECT");
        let zero = e
            .first_match(&ConnMeta {
                dscp: Some(0),
                ..Default::default()
            })
            .expect("hit");
        assert_eq!(zero.target, "ZERO");
    }

    #[test]
    fn enrichment_hints_are_conservative() {
        let e = engine(&["DOMAIN,example.com,DIRECT", "MATCH,PROXY"]);
        assert!(!e.may_need_dst_ip());
        assert!(!e.may_need_process());
    }

    #[test]
    fn process_hint_without_geo() {
        let e = engine(&["PROCESS-NAME,curl,PROXY", "MATCH,FINAL"]);
        assert!(e.may_need_process());
        assert!(!e.may_need_dst_ip());
        let e = engine(&["IP-CIDR,10.0.0.0/8,DIRECT", "MATCH,PROXY"]);
        assert!(e.may_need_dst_ip());
    }

    #[test]
    fn meow_conn_type_mapping() {
        assert_eq!(in_type_from_meow_name("Socks5"), Some(InType::Socks5));
        assert_eq!(in_type_from_meow_name("TProxy"), Some(InType::Tproxy));
        assert_eq!(in_type_from_meow_name("Anytls"), Some(InType::AnyTls));
        assert_eq!(in_type_from_meow_name("WireGuard"), None);
        assert_eq!(in_type_from_meow_name("Nope"), None);
    }
}
