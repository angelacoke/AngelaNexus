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

use meow_common::{Metadata, Network, Rule, RuleMatchHelper};
use nexus_rule_match::adapter::{ConnMeta, KernelRuleEngine};
use nexus_rule_match::{LoadErrorKind, LoadOptions};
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
    /// Shadow gate verdict: the Nexus engine loaded and every
    /// probe agreed with the legacy engine.
    pub fn gate_passed(&self) -> bool {
        matches!(self.rule_engine, RuleEngineStage::Compared) && self.disagreements.is_empty()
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

fn rule_lines(config: &Value) -> Vec<String> {
    match config.get("rules") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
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

    let lines = rule_lines(&config);
    let mut report = ShadowReport {
        script: script_stage,
        rule_engine: RuleEngineStage::NoRules,
        rule_count: lines.len(),
        probes: probes.len(),
        agreements: 0,
        disagreements: Vec::new(),
        warnings: Vec::new(),
    };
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

    let ctx = meow_rules::ParserContext::default();
    let mut legacy_rules: Vec<Box<dyn Rule>> = Vec::with_capacity(lines.len());
    for line in &lines {
        match meow_rules::parse_rule(line, &ctx) {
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
