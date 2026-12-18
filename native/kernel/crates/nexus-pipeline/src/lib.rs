//! Import-pipeline shadow mode (merge batch 3).
//!
//! Wires the two Nexus-owned engines into the import pipeline
//! **without switching any production path**:
//!
//! 1. **Managed script** ([`nexus_script`]): when enabled, the
//!    bundled override script transforms the imported config exactly
//!    as it will in production. The transformed config is what the
//!    rest of the shadow run inspects — script output is never
//!    silently replaced by the pre-script config on failure; a
//!    script error aborts the shadow run with the error surfaced
//!    (fail-closed, same contract as `nexus-script` itself).
//! 2. **Rule matching** ([`nexus_rule_match`]): the transformed
//!    config's `rules:` lines are loaded into both the Nexus engine
//!    and the legacy `meow-rules` engine, and a probe set is
//!    classified by both. Every disagreement is reported; nothing
//!    is routed by the Nexus verdict yet. This is the shadow gate
//!    from `nexus-rule-match`'s switch plan: zero unexplained
//!    disagreements on real configs before the hot path switches.
//!
//! Whole-set fallback contract is preserved: if the Nexus engine
//! rejects the rule set as `Unsupported` (unknown rule type,
//! unsupplied RULE-SET provider, regexp2-only construct, …) the
//! report says so explicitly and the legacy engine remains the
//! only verdict — never a per-rule mix, never an approximation.
//!
//! Privacy: this crate takes config text in memory, returns counts
//! and rule indices/targets, and logs nothing. Probe hosts are
//! caller-supplied; reports carry them back only inside
//! disagreement entries the caller asked for. No network, no
//! filesystem.

use std::net::IpAddr;
use std::sync::Arc;

use meow_common::{Metadata, Network, Rule, RuleMatchHelper};
use nexus_rule_match::adapter::{ConnMeta, KernelRuleEngine};
use nexus_rule_match::{LoadErrorKind, LoadOptions, ProviderBehavior};
use nexus_script::{ScriptEngine, ScriptError};
use serde_json::Value;

/// One probe connection to classify with both engines.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub host: String,
    pub dst_ip: Option<IpAddr>,
    pub src_ip: Option<IpAddr>,
    pub dst_port: u16,
    pub src_port: u16,
    pub process: String,
    pub udp: bool,
    /// Originating process UID; `None` when unknown (never matches
    /// a UID rule on either engine). `Some(0)` is a real probe
    /// value: the engines deliberately differ on `UID,0` (Nexus
    /// follows mihomo — never matches; legacy meow-rules matches
    /// `Some(0)`), and the shadow run must be able to surface
    /// that disagreement instead of hiding it behind a default.
    pub uid: Option<u32>,
}

/// Shadow-run switches. Defaults mirror the intended production
/// wiring: managed script on, rule shadow on.
#[derive(Clone, Debug)]
pub struct ShadowOptions {
    /// Run the bundled managed script over the config first.
    pub managed_script: bool,
    /// Custom override script instead of the bundled one
    /// (implies the script stage runs).
    pub custom_script: Option<String>,
    /// Load options for the Nexus rule engine (geo dir, sub-rules,
    /// rule providers). Default supplies none, so a config using
    /// RULE-SET / GEOIP without host-supplied data reports
    /// `Unsupported` whole-set fallback, as designed.
    pub load_options: LoadOptions,
}

impl Default for ShadowOptions {
    fn default() -> Self {
        Self {
            managed_script: true,
            custom_script: None,
            load_options: LoadOptions::default(),
        }
    }
}

/// What the script stage did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptStage {
    /// Script stage disabled by options; config inspected as-is.
    Skipped,
    /// Script ran; counts are from the transformed config.
    Applied {
        proxies: usize,
        groups: usize,
        rules: usize,
        rule_providers: usize,
    },
}

/// Nexus-engine load outcome for the transformed rule set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleEngineStage {
    /// Both engines loaded; probes were compared.
    Compared,
    /// Nexus engine rejected the whole set as unsupported; legacy
    /// engine stays authoritative. Carries the load error text.
    UnsupportedFallback { reason: String },
    /// Rule set is malformed (mihomo would reject it too) or the
    /// legacy engine could not parse a line. Carries the error.
    Invalid { reason: String },
    /// Config carries no `rules:` lines; nothing to compare.
    NoRules,
}

/// One probe where the two engines' first hits differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disagreement {
    pub probe_index: usize,
    pub host: String,
    /// (rule index, target) from the Nexus engine.
    pub nexus: Option<(usize, String)>,
    /// (rule index, target) from the legacy engine.
    pub legacy: Option<(usize, String)>,
}

/// Full shadow report. Counts and verdicts only — no config text,
/// no credentials.
#[derive(Clone, Debug)]
pub struct ShadowReport {
    pub script: ScriptStage,
    pub rule_engine: RuleEngineStage,
    pub rule_count: usize,
    pub probes: usize,
    pub agreements: usize,
    pub disagreements: Vec<Disagreement>,
    /// Non-fatal Nexus load warnings (e.g. skipped provider lines).
    pub warnings: Vec<String>,
}

impl ShadowReport {
    /// Shadow gate verdict: the Nexus engine loaded, at least one
    /// probe actually ran, and every probe agreed with the legacy
    /// engine. An empty probe set proves nothing, so the gate
    /// stays closed when no probes were run.
    pub fn gate_passed(&self) -> bool {
        self.probes > 0
            && matches!(self.rule_engine, RuleEngineStage::Compared)
            && self.disagreements.is_empty()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ShadowError {
    #[error("config is not valid YAML: {0}")]
    Yaml(String),
    #[error("config root is not a mapping")]
    NotAMapping,
    #[error("managed script failed (fail-closed, config not used): {0}")]
    Script(#[from] ScriptError),
}

fn count(config: &Value, key: &str) -> usize {
    match config.get(key) {
        Some(Value::Array(a)) => a.len(),
        Some(Value::Object(o)) => o.len(),
        _ => 0,
    }
}

/// Extract the `rules:` lines. A present-but-malformed `rules`
/// value — not an array, or an array with a non-string entry — is
/// an error, never silently filtered: dropping an entry would let
/// both engines compare a subset of the input and pass the gate
/// without checking the full rule set. The error carries the
/// entry count when known so the report stays accurate.
fn rule_lines(config: &Value) -> Result<Vec<String>, (usize, String)> {
    match config.get("rules") {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => {
            let mut lines = Vec::with_capacity(a.len());
            for (i, v) in a.iter().enumerate() {
                match v.as_str() {
                    Some(line) => lines.push(line.to_string()),
                    None => {
                        return Err((
                            a.len(),
                            format!("rules[{i}] is not a string; rule entries must be strings"),
                        ));
                    }
                }
            }
            Ok(lines)
        }
        Some(_) => Err((0, "rules is not an array".to_string())),
    }
}

/// Build the legacy engine's provider scope from the same
/// host-supplied providers the Nexus engine loads, so a top-level
/// `RULE-SET` referencing a supplied provider is compared
/// equivalently on both sides instead of the legacy parser
/// rejecting it as unknown. First definition of a name wins,
/// mirroring the Nexus engine's provider lookup.
fn legacy_rule_sets(
    options: &ShadowOptions,
    ctx: &meow_rules::ParserContext,
) -> meow_rules::RuleSets {
    let mut sets = meow_rules::RuleSets::new();
    for (name, spec) in &options.load_options.providers {
        let behavior = match spec.behavior {
            ProviderBehavior::Domain => meow_rules::RuleSetBehavior::Domain,
            ProviderBehavior::IpCidr => meow_rules::RuleSetBehavior::IpCidr,
            ProviderBehavior::Classical => meow_rules::RuleSetBehavior::Classical,
        };
        sets.entry(name.clone()).or_insert_with(|| {
            let set: Arc<dyn meow_rules::RuleSet> =
                Arc::from(meow_rules::build_rule_set(behavior, &spec.payload, ctx));
            set
        });
    }
    sets
}


/// Scan rule lines (incl. logic-nested and provider payloads) for
/// GEOIP / SRC-GEOIP / GEOSITE payloads. Segment scan over
/// `,()` delimiters, restricted to predicate positions: the type
/// segment must open the line or a parenthesised sub-rule. A geo
/// type name in payload/target position (e.g. a proxy-group named
/// GEOIP: `DOMAIN,example.com,GEOIP,unused`) is not a geo
/// predicate and must not trigger geo supply.
fn geo_payloads(lines: &[String], options: &ShadowOptions) -> (Vec<String>, Vec<String>) {
    let mut countries: Vec<String> = Vec::new();
    let mut categories: Vec<String> = Vec::new();
    let mut scan = |line: &str| {
        let segs: Vec<&str> = line
            .split([',', '(', ')'])
            .map(str::trim)
            .collect();
        for (i, w) in segs.windows(2).enumerate() {
            // Predicate position: first segment, or right after a
            // '(' / logic wrapper (empty segment from the delimiter
            // split, or the AND/OR/NOT keyword itself).
            let predicate = i == 0
                || segs[i - 1].is_empty()
                || matches!(
                    segs[i - 1].to_ascii_uppercase().as_str(),
                    "AND" | "OR" | "NOT"
                );
            if !predicate {
                continue;
            }
            let ty = w[0].to_ascii_uppercase();
            let payload = w[1].trim_start_matches('!').to_ascii_lowercase();
            if payload.is_empty() {
                continue;
            }
            match ty.as_str() {
                "GEOIP" | "SRC-GEOIP" => {
                    if !countries.contains(&payload) {
                        countries.push(payload);
                    }
                }
                "GEOSITE" => {
                    let cat = payload.split('@').next().unwrap_or("").trim().to_string();
                    if !cat.is_empty() && !categories.contains(&cat) {
                        categories.push(cat);
                    }
                }
                _ => {}
            }
        }
    };
    for line in lines {
        scan(line);
    }
    for (_, spec) in &options.load_options.providers {
        for line in &spec.payload {
            scan(line);
        }
    }
    (countries, categories)
}

/// GEOIP,lan equivalent ranges (Go netip IsPrivate/IsUnspecified/
/// IsLoopback/IsMulticast/IsLinkLocalUnicast), including the
/// 4-in-6 mapped forms Go judges by the embedded v4 (except
/// ::ffff:0.0.0.0, which Go does not call unspecified).
fn lan_ranges() -> meow_rules::ip_set::IpRangeSet {
    let nets: Vec<ipnet::IpNet> = [
        "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "0.0.0.0/32",
        "127.0.0.0/8", "224.0.0.0/4", "169.254.0.0/16",
        "fc00::/7", "::/128", "::1/128", "ff00::/8", "fe80::/10",
        "::ffff:10.0.0.0/104", "::ffff:172.16.0.0/108",
        "::ffff:192.168.0.0/112", "::ffff:127.0.0.0/104",
        "::ffff:224.0.0.0/100", "::ffff:169.254.0.0/112",
    ]
    .iter()
    .map(|n| n.parse().expect("static lan net"))
    .collect();
    meow_rules::ip_set::IpRangeSet::from_nets(nets)
}

/// Build the legacy engine's ParserContext from the SAME geo data
/// the Nexus engine reads (`load_options.data_dir`: GeoIP.dat /
/// GeoSite.dat), so GEOIP/GEOSITE rules compare same-source
/// instead of legacy rejecting GEOIP for lack of an MMDB.
/// Supply failure is surfaced as Invalid — never silently compared
/// against an empty geo context.
fn legacy_parser_context(
    lines: &[String],
    options: &ShadowOptions,
) -> Result<meow_rules::ParserContext, String> {
    let (countries, categories) = geo_payloads(lines, options);
    let data_dir = &options.load_options.data_dir;
    let geoip = if countries.is_empty() {
        None
    } else {
        let mut by_country = std::collections::HashMap::new();
        for code in &countries {
            let set = if code == "lan" {
                lan_ranges()
            } else {
                let cidrs = nexus_rule_match::geoip_cidrs(data_dir, code)
                    .map_err(|e| format!("legacy geo supply GEOIP,{code}: {e}"))?;
                let nets: Vec<ipnet::IpNet> = cidrs
                    .into_iter()
                    .map(|(addr, prefix)| {
                        ipnet::IpNet::new(addr, prefix)
                            .map_err(|e| format!("legacy geo supply GEOIP,{code}: {e}"))
                    })
                    .collect::<Result<_, _>>()?;
                meow_rules::ip_set::IpRangeSet::from_nets(nets)
            };
            by_country.insert(code.to_ascii_uppercase(), Arc::new(set));
        }
        Some(Arc::new(
            meow_rules::country_index::CountryIndex::from_ranges(by_country),
        ))
    };
    let geosite = if categories.is_empty() {
        None
    } else {
        let allowed: std::collections::HashSet<String> = categories.iter().cloned().collect();
        let mut loaded = None;
        for name in ["GeoSite.dat", "geosite.dat"] {
            let path = data_dir.join(name);
            if path.exists() {
                loaded = Some(
                    meow_rules::geosite::GeositeDB::load_from_path(&path, Some(&allowed))
                        .map_err(|e| format!("legacy geo supply GEOSITE: {e:?}"))?,
                );
                break;
            }
        }
        match loaded {
            Some(db) => Some(Arc::new(db)),
            None => {
                return Err(format!(
                    "legacy geo supply GEOSITE: no GeoSite.dat in {}",
                    data_dir.display()
                ))
            }
        }
    };
    Ok(meow_rules::ParserContext {
        geoip,
        asn: None,
        geosite,
    })
}

/// Run one shadow pass over `config_yaml`.
///
/// The script stage (when enabled) transforms the config first;
/// rule comparison always inspects the post-script config, which
/// is the config production would route with.
pub fn run_shadow(
    config_yaml: &str,
    probes: &[Probe],
    options: &ShadowOptions,
) -> Result<ShadowReport, ShadowError> {
    let mut config: Value =
        serde_saphyr::from_str(config_yaml).map_err(|e| ShadowError::Yaml(e.to_string()))?;
    if !config.is_object() {
        return Err(ShadowError::NotAMapping);
    }

    let script_stage = if options.managed_script || options.custom_script.is_some() {
        let engine = ScriptEngine::new();
        config = match &options.custom_script {
            Some(script) => engine.run(script, &config)?,
            None => engine.run_managed(&config)?,
        };
        ScriptStage::Applied {
            proxies: count(&config, "proxies"),
            groups: count(&config, "proxy-groups"),
            rules: count(&config, "rules"),
            rule_providers: count(&config, "rule-providers"),
        }
    } else {
        ScriptStage::Skipped
    };

    let (lines, malformed) = match rule_lines(&config) {
        Ok(lines) => (lines, None),
        Err((count, reason)) => (Vec::new(), Some((count, reason))),
    };
    let mut report = ShadowReport {
        script: script_stage,
        rule_engine: RuleEngineStage::NoRules,
        rule_count: malformed.as_ref().map_or(lines.len(), |(count, _)| *count),
        probes: probes.len(),
        agreements: 0,
        disagreements: Vec::new(),
        warnings: Vec::new(),
    };
    if let Some((_, reason)) = malformed {
        report.rule_engine = RuleEngineStage::Invalid { reason };
        return Ok(report);
    }
    if lines.is_empty() {
        return Ok(report);
    }

    // Nexus engine first: an Unsupported verdict (e.g. RULE-SET
    // whose provider payload the host has not supplied) is the
    // designed whole-set fallback, and must not be masked by the
    // legacy parser also rejecting that line without its provider
    // context.
    let nexus_engine = match KernelRuleEngine::load(&lines, &options.load_options) {
        Ok(engine) => engine,
        Err(e) => {
            report.rule_engine = match e.kind {
                LoadErrorKind::Unsupported => RuleEngineStage::UnsupportedFallback {
                    reason: e.to_string(),
                },
                LoadErrorKind::Invalid => RuleEngineStage::Invalid {
                    reason: e.to_string(),
                },
            };
            return Ok(report);
        }
    };
    report.warnings = nexus_engine.warnings().to_vec();

    let ctx = match legacy_parser_context(&lines, options) {
        Ok(ctx) => ctx,
        Err(reason) => {
            report.rule_engine = RuleEngineStage::Invalid { reason };
            return Ok(report);
        }
    };
    let rule_sets = legacy_rule_sets(options, &ctx);
    let mut legacy_rules: Vec<Box<dyn Rule>> = Vec::with_capacity(lines.len());
    for line in &lines {
        match meow_rules::parse_rule_with_rule_sets(line, &ctx, &rule_sets) {
            Ok(rule) => legacy_rules.push(rule),
            Err(e) => {
                report.rule_engine = RuleEngineStage::Invalid {
                    reason: format!("legacy engine rejected a rule line: {e}"),
                };
                return Ok(report);
            }
        }
    }
    report.rule_engine = RuleEngineStage::Compared;

    let helper = RuleMatchHelper;
    for (i, probe) in probes.iter().enumerate() {
        let meta = Metadata {
            network: if probe.udp {
                Network::Udp
            } else {
                Network::Tcp
            },
            host: probe.host.as_str().into(),
            dst_ip: probe.dst_ip,
            src_ip: probe.src_ip,
            dst_port: probe.dst_port,
            src_port: probe.src_port,
            process: probe.process.as_str().into(),
            uid: probe.uid,
            ..Default::default()
        };
        let legacy = legacy_rules
            .iter()
            .enumerate()
            .find(|(_, r)| r.match_metadata(&meta, &helper))
            .map(|(idx, r)| (idx, r.adapter().to_string()));

        let conn = ConnMeta {
            host: &probe.host,
            dst_ip: probe.dst_ip,
            src_ip: probe.src_ip,
            dst_port: probe.dst_port,
            src_port: probe.src_port,
            process: &probe.process,
            udp: probe.udp,
            uid: probe.uid,
            ..Default::default()
        };
        let nexus = nexus_engine
            .first_match(&conn)
            .map(|m| (m.index, m.target.to_string()));

        if nexus == legacy {
            report.agreements += 1;
        } else {
            report.disagreements.push(Disagreement {
                probe_index: i,
                host: probe.host.clone(),
                nexus,
                legacy,
            });
        }
    }
    Ok(report)
}

#[cfg(test)]
mod geo_payload_tests {
    use super::*;

    #[test]
    fn geo_discovery_only_predicate_positions() {
        let lines: Vec<String> = [
            "GEOIP,CN,DIRECT,no-resolve",
            // GEOIP as target (proxy-group name) + trailing field:
            // not a geo predicate, must not supply country "unused".
            "DOMAIN,example.com,GEOIP,unused",
            // GEOIP as payload: not a geo predicate either.
            "DOMAIN,GEOIP,DIRECT",
            "AND,((GEOSITE,cn@!ads),(SRC-GEOIP,US)),PROXY",
            "MATCH,GEOSITE",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let (countries, categories) = geo_payloads(&lines, &ShadowOptions::default());
        assert_eq!(countries, vec!["cn".to_string(), "us".to_string()]);
        assert_eq!(categories, vec!["cn".to_string()]);
    }
}
