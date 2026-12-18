//! Rule matching engine for the Nexus unified kernel.
//!
//! Migrated 2026-12-17 from angelaclash-core `crates/rule-match`
//! (package `angelaclash-rule-match` 0.1.0, GPL-3.0-only) as the first
//! module absorbed into the meow-rs-based kernel; see README.md for
//! provenance, the adapter layer, and the hot-path switch plan.
//!
//! Semantics target mihomo's rule engine exactly (v1.19.35 baseline):
//! same rule types, same first-hit priority, same edge cases. Correctness
//! is defined by golden-corpus differential tests against mihomo itself,
//! not by this documentation.
//!
//! The engine does not linear-scan: top-level rules are split into
//! per-type indexes, each returning its minimum matching rule index;
//! the global minimum is the first hit. Rules that cannot be indexed
//! (logic, regex, geosite/geoip, wildcard, sub-rule, rule-set) are
//! evaluated in ascending index order with pruning by the current best.
//!
//! Load-time contract: anything this module cannot evaluate with exact
//! mihomo semantics fails loading with [`LoadErrorKind::Unsupported`], so
//! the host can fall back to the Go implementation for the whole rule set.
//! It never silently mismatches.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fmt;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use aho_corasick::AhoCorasick;
use regex::Regex;

pub mod adapter;
pub mod corpus;
pub mod ffi;
mod mmdb;

/// Why loading a rule set failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoadErrorKind {
    /// The rule set uses something this module cannot evaluate with exact
    /// mihomo semantics (unsupported rule type, regexp2-only regex
    /// dialect, MRS rule-provider format, missing provider, ...).
    /// The host should fall back to the Go implementation for the whole set.
    Unsupported,
    /// The rule set is malformed; mihomo would reject it too.
    Invalid,
}

#[derive(Clone, Debug)]
pub struct LoadError {
    pub kind: LoadErrorKind,
    pub message: String,
}

impl LoadError {
    pub fn unsupported(message: impl Into<String>) -> LoadError {
        LoadError {
            kind: LoadErrorKind::Unsupported,
            message: message.into(),
        }
    }
    pub fn invalid(message: impl Into<String>) -> LoadError {
        LoadError {
            kind: LoadErrorKind::Invalid,
            message: message.into(),
        }
    }
    pub fn is_unsupported(&self) -> bool {
        self.kind == LoadErrorKind::Unsupported
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            LoadErrorKind::Unsupported => "unsupported",
            LoadErrorKind::Invalid => "invalid",
        };
        write!(f, "{kind}: {}", self.message)
    }
}

impl std::error::Error for LoadError {}

impl From<String> for LoadError {
    fn from(message: String) -> Self {
        LoadError::invalid(message)
    }
}

impl From<&str> for LoadError {
    fn from(message: &str) -> Self {
        LoadError::invalid(message)
    }
}

type Res<T> = Result<T, LoadError>;

fn err<T>(msg: impl Into<String>) -> Res<T> {
    Err(LoadError::invalid(msg))
}

fn unsupported<T>(msg: impl Into<String>) -> Res<T> {
    Err(LoadError::unsupported(msg))
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Inbound listener type, mirroring mihomo's `constant.Type` order.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum InType {
    #[default]
    Http = 0,
    Https,
    Socks4,
    Socks5,
    Shadowsocks,
    Snell,
    Vmess,
    Vless,
    Redir,
    Tproxy,
    Trojan,
    Tunnel,
    Tun,
    Tuic,
    Hysteria2,
    AnyTls,
    Mieru,
    Sudoku,
    TrustTunnel,
    ShadowQuic,
    Inner,
}

impl InType {
    /// Parse the mihomo name (case-insensitive), e.g. "SOCKS5", "Tun".
    pub fn from_repr(v: u8) -> Option<InType> {
        use InType::*;
        Some(match v {
            0 => Http,
            1 => Https,
            2 => Socks4,
            3 => Socks5,
            4 => Shadowsocks,
            5 => Snell,
            6 => Vmess,
            7 => Vless,
            8 => Redir,
            9 => Tproxy,
            10 => Trojan,
            11 => Tunnel,
            12 => Tun,
            13 => Tuic,
            14 => Hysteria2,
            15 => AnyTls,
            16 => Mieru,
            17 => Sudoku,
            18 => TrustTunnel,
            19 => ShadowQuic,
            20 => Inner,
            _ => return None,
        })
    }

    pub fn from_name(name: &str) -> Option<InType> {
        Some(match upper_string(name).as_str() {
            "HTTP" => InType::Http,
            "HTTPS" => InType::Https,
            "SOCKS4" => InType::Socks4,
            "SOCKS5" => InType::Socks5,
            "SHADOWSOCKS" => InType::Shadowsocks,
            "SNELL" => InType::Snell,
            "VMESS" => InType::Vmess,
            "VLESS" => InType::Vless,
            "REDIR" => InType::Redir,
            "TPROXY" => InType::Tproxy,
            "TROJAN" => InType::Trojan,
            "TUNNEL" => InType::Tunnel,
            "TUN" => InType::Tun,
            "TUIC" => InType::Tuic,
            "HYSTERIA2" => InType::Hysteria2,
            "ANYTLS" => InType::AnyTls,
            "MIERU" => InType::Mieru,
            "SUDOKU" => InType::Sudoku,
            "TRUSTTUNNEL" => InType::TrustTunnel,
            "SHADOWQUIC" => InType::ShadowQuic,
            "INNER" => InType::Inner,
            _ => return None,
        })
    }
}

/// One connection to classify. String fields are matched with the same
/// case rules mihomo applies per rule type; IPs keep the IPv4 vs
/// IPv4-in-IPv6 distinction (`::ffff:1.2.3.4` is IPv6, as in Go netip).
#[derive(Clone, Copy, Debug, Default)]
pub struct Query<'a> {
    pub host: &'a str,
    pub dst_ip: Option<std::net::IpAddr>,
    pub src_ip: Option<std::net::IpAddr>,
    pub dst_port: u16,
    pub src_port: u16,
    pub in_port: u16,
    pub process: &'a str,
    pub process_path: &'a str,
    pub in_name: &'a str,
    pub in_user: &'a str,
    pub rematch_name: &'a str,
    pub in_type: InType,
    /// `None` = not supplied by the inbound (e.g. non-TProxy listeners):
    /// DSCP rules never match, including `DSCP,0`. `Some(0)` is a real
    /// DSCP value and does match. (Nexus migration: was `u8` defaulting
    /// to 0, which silently matched `DSCP,0` for every connection —
    /// same class of bug meow-common's `Metadata.dscp: Option<u8>`
    /// fixed. Golden corpus queries carry explicit values, so wrapping
    /// them in `Some` preserves the verified semantics exactly.)
    pub dscp: Option<u8>,
    /// `None` = unknown. UID rules never match on `None`; `Some(0)`
    /// also never matches `UID,0` (mihomo semantics, golden-verified;
    /// note meow-rules would match `Some(0)` — known divergence, see
    /// README "Semantic gaps").
    pub uid: Option<u32>,
    pub udp: bool,
}

/// First-hit verdict: rule index plus its target adapter name. For a
/// SUB-RULE hit the target is the inner rule's adapter, as in mihomo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match<'a> {
    pub index: u32,
    pub target: &'a str,
}

/// Rule-provider behavior, mirroring mihomo's `rule-providers` behavior.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProviderBehavior {
    Domain,
    IpCidr,
    Classical,
}

/// A rule provider supplied by the host (payload lines already fetched;
/// this module never does network or file fetching for providers).
#[derive(Clone, Debug)]
pub struct ProviderSpec {
    pub behavior: ProviderBehavior,
    pub payload: Vec<String>,
}

/// Everything besides the rule list itself that loading may need.
#[derive(Clone, Debug, Default)]
pub struct LoadOptions {
    /// Directory containing GeoSite.dat / GeoIP.dat / ASN.mmdb.
    pub data_dir: PathBuf,
    /// Named sub-rule sets for SUB-RULE, by set name.
    pub sub_rules: Vec<(String, Vec<String>)>,
    /// Rule providers for RULE-SET, by provider name.
    pub providers: Vec<(String, ProviderSpec)>,
}

// ---------------------------------------------------------------------------
// IP 地址（对齐 Go netip.Addr 语义）
// ---------------------------------------------------------------------------

/// fam: 0=无效, 4=IPv4, 6=IPv6（::ffff:a.b.c.d 是 v6，与 Go netip 一致）。
/// v4 地址存于 v 的低 32 位。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[doc(hidden)]
pub struct Ip {
    fam: u8,
    v: u128,
}

impl Ip {
    const INVALID: Ip = Ip { fam: 0, v: 0 };
    fn to_ip_addr(self) -> Option<std::net::IpAddr> {
        match self.fam {
            4 => Some(std::net::IpAddr::V4(std::net::Ipv4Addr::from(
                self.v as u32,
            ))),
            6 => Some(std::net::IpAddr::V6(std::net::Ipv6Addr::from(self.v))),
            _ => None,
        }
    }
    fn v4(x: u32) -> Ip {
        Ip {
            fam: 4,
            v: x as u128,
        }
    }
    fn v6(x: u128) -> Ip {
        Ip { fam: 6, v: x }
    }
    fn is_valid(&self) -> bool {
        self.fam != 0
    }
    fn is4in6(&self) -> bool {
        self.fam == 6 && (self.v >> 32) == 0xffff
    }
    /// 若为 v4 或 4in6，返回内嵌的 v4 值。
    fn as4(&self) -> Option<u32> {
        if self.fam == 4 || self.is4in6() {
            Some(self.v as u32)
        } else {
            None
        }
    }
}

impl From<std::net::IpAddr> for Ip {
    fn from(a: std::net::IpAddr) -> Ip {
        match a {
            std::net::IpAddr::V4(v4) => Ip::v4(u32::from(v4)),
            std::net::IpAddr::V6(v6) => Ip::v6(u128::from(v6)),
        }
    }
}

impl fmt::Display for Ip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.fam {
            4 => write!(f, "{}", std::net::Ipv4Addr::from(self.v as u32)),
            6 => write!(f, "{}", std::net::Ipv6Addr::from(self.v)),
            _ => write!(f, ""),
        }
    }
}

/// 严格 IPv4 解析（对齐 Go netip：四段十进制、无前导零、每段 <=255）。
fn parse_ipv4(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    let mut parts = [0u32; 4];
    let mut pi = 0usize;
    let mut i = 0usize;
    while pi < 4 {
        let start = i;
        let mut val: u32 = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            val = val * 10 + (b[i] - b'0') as u32;
            if val > 255 {
                return None;
            }
            i += 1;
        }
        let digits = i - start;
        if digits == 0 || digits > 3 {
            return None;
        }
        if digits > 1 && b[start] == b'0' {
            return None; // 前导零，Go 拒绝
        }
        parts[pi] = val;
        pi += 1;
        if pi < 4 {
            if i >= b.len() || b[i] != b'.' {
                return None;
            }
            i += 1;
        }
    }
    if i != b.len() {
        return None;
    }
    Some((parts[0] << 24) | (parts[1] << 16) | (parts[2] << 8) | parts[3])
}

/// 对齐 Go netip.ParseAddr：v6 可带 %zone（zone 在匹配时被 WithZone("") 去掉，
/// 这里直接丢弃）；v4 不许带 zone。
fn parse_addr(s: &str) -> Option<Ip> {
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let addr_part = match s.split_once('%') {
            Some((a, zone)) => {
                if zone.is_empty() {
                    return None;
                }
                a
            }
            None => s,
        };
        // Rust 的 Ipv6Addr 解析同样拒绝 v4 段前导零等非法形式。
        let a: std::net::Ipv6Addr = addr_part.parse().ok()?;
        Some(Ip::v6(u128::from(a)))
    } else {
        if s.contains('%') {
            return None;
        }
        parse_ipv4(s).map(Ip::v4)
    }
}

/// 对齐 Go netip.ParsePrefix：不掩码；bits 不许前导零（如 /08 非法）、不许负数；
/// 地址不许带 zone。
fn parse_prefix(s: &str) -> Res<(Ip, u8)> {
    let (addr_s, bits_s) = match s.split_once('/') {
        Some(x) => x,
        None => return err(format!("invalid prefix {s:?}: missing /")),
    };
    if addr_s.contains('%') {
        return err(format!("invalid prefix {s:?}: zone not allowed"));
    }
    let ip = match parse_addr(addr_s) {
        Some(ip) => ip,
        None => return err(format!("invalid prefix {s:?}: bad address")),
    };
    if bits_s.is_empty()
        || !bits_s.bytes().all(|c| c.is_ascii_digit())
        || (bits_s.len() > 1 && bits_s.starts_with('0'))
    {
        return err(format!("invalid prefix {s:?}: bad bits"));
    }
    let bits: u32 = bits_s
        .parse()
        .map_err(|_| format!("invalid prefix {s:?}"))?;
    let max = if ip.fam == 4 { 32 } else { 128 };
    if bits > max {
        return err(format!("invalid prefix {s:?}: bits out of range"));
    }
    Ok((ip, bits as u8))
}

/// 前缀的闭区间 [start, end]（掩码后）。bits 已校验 <= 地址位数。
fn prefix_range(ip: Ip, bits: u8) -> (u128, u128) {
    let width: u32 = if ip.fam == 4 { 32 } else { 128 };
    if bits == 0 {
        let end = if width == 32 {
            u32::MAX as u128
        } else {
            u128::MAX
        };
        return (0, end);
    }
    let host_bits = width - bits as u32;
    let start = (ip.v >> host_bits) << host_bits;
    let end = start | ((1u128 << host_bits) - 1);
    (start, end)
}

/// netip.Prefix.Contains：同族才可能包含（v4 前缀不含 4in6），只比前缀位。
fn prefix_contains(pfx: Ip, bits: u8, ip: Ip) -> bool {
    if !ip.is_valid() || pfx.fam != ip.fam {
        return false;
    }
    let (start, end) = prefix_range(pfx, bits);
    ip.v >= start && ip.v <= end
}

/// GEOIP lan：对齐 Go netip 的 IsPrivate||IsUnspecified||IsLoopback||
/// IsMulticast||IsLinkLocalUnicast（实测 Go 1.25 netip：IsPrivate 不含
/// 100.64.0.0/10；4in6 按内嵌 v4 判定 private/loopback/multicast/link-local，
/// 但 ::ffff:0.0.0.0 不是 unspecified）。
fn is_lan(ip: Ip) -> bool {
    if let Some(v4) = ip.as4() {
        let a = (v4 >> 24) as u8;
        let b = (v4 >> 16) as u8;
        let private = a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168);
        let unspecified = ip.fam == 4 && v4 == 0;
        let loopback = a == 127;
        let multicast = (224..=239).contains(&a);
        let link_local = a == 169 && b == 254;
        return private || unspecified || loopback || multicast || link_local;
    }
    if ip.fam == 6 {
        let v = ip.v;
        let private = (v >> 121) == 0x7e; // fc00::/7
        let unspecified = v == 0;
        let loopback = v == 1;
        let multicast = (v >> 120) == 0xff; // ff00::/8
        let link_local = (v >> 118) == 0x3fa; // fe80::/10
        return private || unspecified || loopback || multicast || link_local;
    }
    false
}

// ---------------------------------------------------------------------------
// 字符串小工具
// ---------------------------------------------------------------------------

/// Go strings.ToLower 近似：ASCII 快路径，非 ASCII 走 Unicode 小写。
fn lower_into(src: &[u8], out: &mut Vec<u8>) {
    if src.is_ascii() {
        out.extend(src.iter().map(|c| c.to_ascii_lowercase()));
    } else {
        let s = String::from_utf8_lossy(src);
        for ch in s.chars() {
            for lc in ch.to_lowercase() {
                let mut buf = [0u8; 4];
                out.extend_from_slice(lc.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
}

/// Borrow when already lowercase (the common case for hostnames),
/// allocate only when case folding changes something.
fn lower_cow(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().all(|b| !b.is_ascii_uppercase())
        && (s.is_ascii() || !s.chars().any(|c| c.is_uppercase()))
    {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(lower_string(s))
    }
}

fn lower_string(s: &str) -> String {
    let mut v = Vec::with_capacity(s.len());
    lower_into(s.as_bytes(), &mut v);
    // 输入是合法 UTF-8，小写后仍是合法 UTF-8
    unsafe { String::from_utf8_unchecked(v) }
}

fn upper_string(s: &str) -> String {
    if s.is_ascii() {
        s.to_ascii_uppercase()
    } else {
        s.chars().flat_map(|c| c.to_uppercase()).collect()
    }
}

/// 子串包含（std 的 str::contains 有 memchr 加速；这里按字节走）。
fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    // 两边都是合法 UTF-8 时可用 str::contains；否则退化为朴素搜索。
    if let (Ok(h), Ok(n)) = (std::str::from_utf8(hay), std::str::from_utf8(needle)) {
        return h.contains(n);
    }
    hay.windows(needle.len()).any(|w| w == needle)
}

/// host 的后缀候选：host 本身及每个 '.' 之后的部分。
/// DOMAIN-SUFFIX/GEOSITE Domain 命中 <=> 某个候选等于 payload。
fn suffix_candidates<'a>(host: &'a [u8], mut f: impl FnMut(&'a [u8]) -> bool) {
    if f(host) {
        return;
    }
    for i in 0..host.len() {
        if host[i] == b'.' && i + 1 < host.len() && f(&host[i + 1..]) {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// 紧凑索引结构
// ---------------------------------------------------------------------------

/// Byte-wise wildcard match, mihomo `component/wildcard` semantics:
/// `*` matches zero or more bytes, `?` exactly one byte.
fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    if pattern == b"*" || pattern == text {
        return true;
    }
    let (mut pi, mut si, mut star, mut last_star) = (0usize, 0usize, usize::MAX, 0usize);
    loop {
        if si >= text.len() {
            break;
        }
        if pi >= pattern.len() {
            if star != usize::MAX {
                pi = star + 1;
                last_star += 1;
                si = last_star;
                continue;
            }
            return false;
        }
        match pattern[pi] {
            b'?' => {}
            b'*' => {
                star = pi;
                last_star = si;
                pi += 1;
                continue;
            }
            c => {
                if c != text[si] {
                    if star != usize::MAX {
                        pi = star + 1;
                        last_star += 1;
                        si = last_star;
                        continue;
                    }
                    return false;
                }
            }
        }
        pi += 1;
        si += 1;
    }
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// Validate + lowercase + split a domain pattern, port of mihomo
/// `trie.ValidAndSplitDomain`: rejects trailing dot, surrounding
/// whitespace, empty labels (except a leading dot-wildcard), partial
/// `*`/`+` labels, and `+` anywhere but the whole first label.
fn valid_and_split_domain(domain: &str) -> Res<Vec<String>> {
    if domain.is_empty() {
        return err("invalid domain: domain is empty");
    }
    if domain.ends_with('.') {
        return err(format!("invalid domain {domain:?}: trailing dot"));
    }
    let first = domain.chars().next().unwrap();
    let last = domain.chars().last().unwrap();
    if first.is_whitespace() || last.is_whitespace() {
        return err(format!("invalid domain {domain:?}: surrounding whitespace"));
    }
    let lowered = lower_string(domain);
    let parts: Vec<String> = lowered.split('.').map(|x| x.to_string()).collect();
    if parts.len() == 1 {
        if parts[0].is_empty() {
            return err("invalid domain: domain is empty");
        }
    } else {
        for (i, part) in parts.iter().enumerate().skip(1) {
            if part.is_empty() {
                return err(format!(
                    "invalid domain {domain:?}: label {} is empty",
                    i + 1
                ));
            }
        }
    }
    for (i, part) in parts.iter().enumerate() {
        if part.contains('+') {
            if part != "+" {
                return err(format!(
                    "invalid domain {domain:?}: '+' wildcard must occupy the entire label {}",
                    i + 1
                ));
            }
            if i != 0 {
                return err(format!(
                    "invalid domain {domain:?}: '+' wildcard is only allowed in the first label"
                ));
            }
            if parts.len() == 1 {
                return err(format!(
                    "invalid domain {domain:?}: '+' wildcard must be followed by another label"
                ));
            }
        }
        if part.contains('*') && part != "*" {
            return err(format!(
                "invalid domain {domain:?}: '*' wildcard must occupy the entire label {}",
                i + 1
            ));
        }
    }
    Ok(parts)
}

/// Label-wise pattern match: pattern labels vs host labels (both already
/// lowercased, host split on '.'). `*` matches exactly one label.
/// A leading empty label (".example.com") is the dot-wildcard:
/// subdomain-only at any depth. A leading "+" ("+.example.com") is
/// apex-or-subdomain. This mirrors mihomo's DomainTrie/DomainSet search.
fn domain_pattern_match(pattern: &[String], host_labels: &[&[u8]]) -> bool {
    if pattern.is_empty() || host_labels.is_empty() {
        return false;
    }
    if pattern[0] == "+" {
        // apex (exact) or subdomain (dot-wildcard)
        return domain_pattern_match(&pattern[1..], host_labels)
            || domain_pattern_match_dot(&pattern[1..], host_labels);
    }
    if pattern[0].is_empty() {
        return domain_pattern_match_dot(&pattern[1..], host_labels);
    }
    if pattern.len() != host_labels.len() {
        return false;
    }
    pattern
        .iter()
        .zip(host_labels.iter())
        .all(|(p, h)| p == "*" || p.as_bytes() == *h)
}

fn domain_pattern_match_dot(pattern: &[String], host_labels: &[&[u8]]) -> bool {
    // host must have at least one more label than the pattern, and its
    // suffix of pattern length must match label-wise.
    if host_labels.len() <= pattern.len() {
        return false;
    }
    let suffix = &host_labels[host_labels.len() - pattern.len()..];
    pattern
        .iter()
        .zip(suffix.iter())
        .all(|(p, h)| p == "*" || p.as_bytes() == *h)
}

fn split_labels(host: &[u8]) -> Vec<&[u8]> {
    host.split(|&c| c == b'.').collect()
}

/// A set of domain patterns (GEOSITE Domain/Full entries, RULE-SET
/// domain behavior). Exact and suffix forms go into sorted sets;
/// patterns containing a `*` label are kept as a short list evaluated
/// label-wise.
#[derive(Default)]
struct DomainPatternSet {
    exact: SortedSet,
    sub_only: SortedSet,
    wildcard_patterns: Vec<Vec<String>>,
}

impl DomainPatternSet {
    fn build(patterns: Vec<Vec<String>>) -> DomainPatternSet {
        let mut exact_items: Vec<String> = Vec::new();
        let mut sub_items: Vec<String> = Vec::new();
        let mut wildcard_patterns: Vec<Vec<String>> = Vec::new();
        for parts in patterns {
            if parts.iter().any(|p| p == "*") {
                wildcard_patterns.push(parts);
            } else if parts[0] == "+" {
                exact_items.push(parts[1..].join("."));
                sub_items.push(parts[1..].join("."));
            } else if parts[0].is_empty() {
                sub_items.push(parts[1..].join("."));
            } else {
                exact_items.push(parts.join("."));
            }
        }
        DomainPatternSet {
            exact: SortedSet::build(exact_items),
            sub_only: SortedSet::build(sub_items),
            wildcard_patterns,
        }
    }

    /// host already lowercased and non-empty.
    fn matches(&self, host: &[u8]) -> bool {
        if self.exact.contains(host) {
            return true;
        }
        // subdomain-only: some proper suffix of host is in the set
        let mut hit = false;
        for i in 0..host.len() {
            if host[i] == b'.' && i + 1 < host.len() && self.sub_only.contains(&host[i + 1..]) {
                hit = true;
                break;
            }
        }
        if hit {
            return true;
        }
        if !self.wildcard_patterns.is_empty() {
            let labels = split_labels(host);
            for pat in &self.wildcard_patterns {
                if domain_pattern_match(pat, &labels) {
                    return true;
                }
            }
        }
        false
    }
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn fx_hash(bytes: &[u8]) -> u64 {
    // FxHash 风格：rotate + multiply，足够域名这类短字符串
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let mut hash: u64 = 0;
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        hash = (hash.rotate_left(5) ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(SEED);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rem.len()].copy_from_slice(rem);
        hash = (hash.rotate_left(5) ^ u64::from_le_bytes(buf)).wrapping_mul(SEED);
    }
    hash ^ (bytes.len() as u64).wrapping_mul(SEED)
}

/// 字符串 -> 最小规则下标 的开放寻址哈希索引。
/// payload 全部拼进一个 arena（按排序后顺序写入，长度由相邻偏移推出），
/// 表里只存条目号+1（u32）。无逐条堆分配。
struct StrIndex {
    arena: Vec<u8>,
    offs: Vec<u32>, // n+1，含哨兵
    idx: Vec<u32>,  // 每条的最小规则下标
    table: Vec<u32>,
    mask: usize,
}

impl StrIndex {
    fn build(mut items: Vec<(String, u32)>) -> StrIndex {
        items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        items.dedup_by(|b, a| a.0 == b.0); // 同 payload 只留最小下标（已排序）
        let n = items.len();
        let cap = if n == 0 {
            0
        } else {
            (n * 2).next_power_of_two().max(16)
        };
        let mut arena = Vec::new();
        let mut offs = Vec::with_capacity(n + 1);
        let mut idx = Vec::with_capacity(n);
        for (s, i) in &items {
            offs.push(arena.len() as u32);
            arena.extend_from_slice(s.as_bytes());
            idx.push(*i);
        }
        offs.push(arena.len() as u32);
        let mut table = vec![0u32; cap];
        let mask = cap.saturating_sub(1);
        for e in 0..n {
            let s = &arena[offs[e] as usize..offs[e + 1] as usize];
            let mut pos = (fx_hash(s) as usize) & mask;
            while table[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            table[pos] = e as u32 + 1;
        }
        StrIndex {
            arena,
            offs,
            idx,
            table,
            mask,
        }
    }

    #[inline]
    fn get(&self, key: &[u8]) -> Option<u32> {
        if self.table.is_empty() {
            return None;
        }
        let mut pos = (fx_hash(key) as usize) & self.mask;
        loop {
            let e = self.table[pos];
            if e == 0 {
                return None;
            }
            let e = (e - 1) as usize;
            if &self.arena[self.offs[e] as usize..self.offs[e + 1] as usize] == key {
                return Some(self.idx[e]);
            }
            pos = (pos + 1) & self.mask;
        }
    }
}

/// 排序字符串集合（GEOSITE 大列表用：arena + 偏移数组，二分查找，省哈希表）。
#[derive(Default)]
struct SortedSet {
    arena: Vec<u8>,
    offs: Vec<u32>, // n+1
}

impl SortedSet {
    fn build(mut items: Vec<String>) -> SortedSet {
        items.sort();
        items.dedup();
        let mut arena = Vec::new();
        let mut offs = Vec::with_capacity(items.len() + 1);
        for s in &items {
            offs.push(arena.len() as u32);
            arena.extend_from_slice(s.as_bytes());
        }
        offs.push(arena.len() as u32);
        SortedSet { arena, offs }
    }
    fn contains(&self, key: &[u8]) -> bool {
        let n = self.offs.len().saturating_sub(1);
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = (lo + hi) / 2;
            let s = &self.arena[self.offs[mid] as usize..self.offs[mid + 1] as usize];
            match s.cmp(key) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return true,
            }
        }
        false
    }
}

/// CIDR 规则分段索引：把一组带规则下标的闭区间扫成不重叠分段，
/// 每段记录覆盖它的最小规则下标；查询二分定位。
/// v4 用 u64 坐标（容纳 end+1=2^32），v6 用 u128。
struct SegIndex<T> {
    starts: Vec<T>,
    idx: Vec<u32>, // u32::MAX = 无覆盖
}

/// events: (坐标, Some((规则下标, 结束坐标含))) 表示区间开始；
///         (坐标, None) 表示某区间在此坐标前结束（仅作分段边界）。
fn build_seg_events<T>(mut events: Vec<(T, Option<(u32, T)>)>, zero: T) -> SegIndex<T>
where
    T: Copy + Ord,
{
    events.sort_by_key(|a| a.0);
    let mut starts: Vec<T> = Vec::new();
    let mut idx: Vec<u32> = Vec::new();
    // 最小堆：(规则下标, 结束坐标)；过期条目惰性弹出。
    let mut heap: BinaryHeap<Reverse<(u32, T)>> = BinaryHeap::new();
    let mut i = 0usize;
    // 首段从 zero 开始（若第一个事件坐标 > zero，前面是无覆盖段）
    let mut seg_start = zero;
    loop {
        // 处理所有坐标 == seg_start 的事件（开始事件入堆）
        while i < events.len() && events[i].0 == seg_start {
            if let Some((rule_idx, end)) = events[i].1 {
                heap.push(Reverse((rule_idx, end)));
            }
            i += 1;
        }
        // 弹出已过期的堆顶
        while let Some(&Reverse((_, end))) = heap.peek() {
            if end < seg_start {
                heap.pop();
            } else {
                break;
            }
        }
        let cur = heap.peek().map(|&Reverse((r, _))| r).unwrap_or(u32::MAX);
        if idx.last() != Some(&cur) {
            starts.push(seg_start);
            idx.push(cur);
        }
        if i >= events.len() {
            break;
        }
        seg_start = events[i].0;
    }
    SegIndex { starts, idx }
}

impl SegIndex<u64> {
    fn build(ranges: &[(u32, u32, u32)]) -> SegIndex<u64> {
        let mut events = Vec::with_capacity(ranges.len() * 2);
        for &(s, e, i) in ranges {
            events.push((s as u64, Some((i, e as u64))));
            events.push((e as u64 + 1, None));
        }
        build_seg_events(events, 0)
    }
    #[inline]
    fn query(&self, ip: u32) -> Option<u32> {
        let pos = self.starts.partition_point(|&s| s <= ip as u64);
        if pos == 0 {
            return None;
        }
        let v = self.idx[pos - 1];
        if v == u32::MAX {
            None
        } else {
            Some(v)
        }
    }
}

impl SegIndex<u128> {
    fn build(ranges: &[(u128, u128, u32)]) -> SegIndex<u128> {
        let mut events = Vec::with_capacity(ranges.len() * 2);
        for &(s, e, i) in ranges {
            events.push((s, Some((i, e))));
            if e < u128::MAX {
                events.push((e + 1, None));
            }
        }
        build_seg_events(events, 0)
    }
    #[inline]
    fn query(&self, ip: u128) -> Option<u32> {
        let pos = self.starts.partition_point(|&s| s <= ip);
        if pos == 0 {
            return None;
        }
        let v = self.idx[pos - 1];
        if v == u32::MAX {
            None
        } else {
            Some(v)
        }
    }
}

/// 合并后的不重叠闭区间集合（GEOIP 成员判定）。
struct IntervalSet<T> {
    starts: Vec<T>,
    ends: Vec<T>,
}

fn build_intervals<T: Copy + Ord>(
    mut ranges: Vec<(T, T)>,
    adjacent: impl Fn(T, T) -> bool,
) -> IntervalSet<T> {
    ranges.sort();
    let mut starts: Vec<T> = Vec::new();
    let mut ends: Vec<T> = Vec::new();
    for (s, e) in ranges {
        if let (Some(&ls), Some(le)) = (starts.last(), ends.last_mut()) {
            let _ = ls;
            if s <= *le || adjacent(*le, s) {
                if e > *le {
                    *le = e;
                }
                continue;
            }
        }
        starts.push(s);
        ends.push(e);
    }
    IntervalSet { starts, ends }
}

impl IntervalSet<u32> {
    fn build(ranges: Vec<(u32, u32)>) -> IntervalSet<u32> {
        build_intervals(ranges, |end, start| end.checked_add(1) == Some(start))
    }
    #[inline]
    fn contains(&self, ip: u32) -> bool {
        let pos = self.starts.partition_point(|&s| s <= ip);
        pos > 0 && ip <= self.ends[pos - 1]
    }
}

impl IntervalSet<u128> {
    fn build(ranges: Vec<(u128, u128)>) -> IntervalSet<u128> {
        build_intervals(ranges, |end, start| end.checked_add(1) == Some(start))
    }
    #[inline]
    fn contains(&self, ip: u128) -> bool {
        let pos = self.starts.partition_point(|&s| s <= ip);
        pos > 0 && ip <= self.ends[pos - 1]
    }
}

// ---------------------------------------------------------------------------
// GeoSite.dat / GeoIP.dat（v2ray protobuf）流式读取
// 只物化命中的 entry，其余 entry 用 seek 跳过（对齐 mihomo memconservative
// loader，避免整文件进内存）。
// ---------------------------------------------------------------------------

/// 返回 (值, 占用字节数)；干净 EOF 返回 None。
fn read_varint(r: &mut impl Read) -> Res<Option<(u64, usize)>> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    let mut n = 0usize;
    let mut buf = [0u8; 1];
    loop {
        match r.read(&mut buf) {
            Ok(0) => {
                if n == 0 {
                    return Ok(None);
                }
                return err("geodata: truncated varint");
            }
            Ok(_) => {}
            Err(e) => return err(format!("geodata read: {e}")),
        }
        n += 1;
        let b = buf[0];
        if shift >= 64 {
            return err("geodata: varint too long");
        }
        result |= ((b & 0x7f) as u64) << shift;
        if b < 0x80 {
            return Ok(Some((result, n)));
        }
        shift += 7;
    }
}

/// 在 dat 文件中找 country_code 与 code EqualFold（ASCII）的 entry，
/// 返回该 entry 中 country_code 字段之后剩余的 protobuf 字节。
fn load_geo_entry(path: &Path, code: &str) -> Res<Vec<u8>> {
    let file = File::open(path)
        .map_err(|e| LoadError::invalid(format!("open {}: {e}", path.display())))?;
    let mut r = BufReader::with_capacity(16 * 1024, file);
    loop {
        // GeoSiteList/GeoIPList: repeated entry = 1 (wire type 2, tag 0x0a)
        let tag = match read_varint(&mut r)? {
            None => {
                return err(format!(
                    "geodata: code {code:?} not found in {}",
                    path.display()
                ))
            }
            Some((t, _)) => t,
        };
        if tag != 0x0a {
            return err(format!(
                "geodata: invalid file {} (tag {tag})",
                path.display()
            ));
        }
        let (entry_len, _) = read_varint(&mut r)?.ok_or("geodata: truncated")?;
        let entry_len = entry_len as usize;
        // entry 内第一个字段应为 country_code = 1 (wire type 2)
        let (inner_tag, tag_n) = read_varint(&mut r)?.ok_or("geodata: truncated entry")?;
        if inner_tag != 0x0a {
            return err("geodata: entry does not start with country_code");
        }
        let (code_len, len_n) = read_varint(&mut r)?.ok_or("geodata: truncated entry")?;
        let code_len = code_len as usize;
        let mut name = vec![0u8; code_len];
        r.read_exact(&mut name)
            .map_err(|e| LoadError::invalid(format!("geodata read: {e}")))?;
        let consumed = tag_n + len_n + code_len;
        if consumed > entry_len {
            return err("geodata: entry length overflow");
        }
        let rest = entry_len - consumed;
        if name.eq_ignore_ascii_case(code.as_bytes()) {
            let mut buf = vec![0u8; rest];
            r.read_exact(&mut buf)
                .map_err(|e| LoadError::invalid(format!("geodata read: {e}")))?;
            return Ok(buf);
        }
        r.seek(SeekFrom::Current(rest as i64))
            .map_err(|e| LoadError::invalid(format!("geodata seek: {e}")))?;
    }
}

/// 内存内 protobuf 字段迭代：回调 (field_number, wire_type, 载荷)。
/// wire 0 载荷为 varint 的小端 8 字节；wire 2 为字节切片；
/// wire 1/5 为定长字节。未知 wire type 报错。
fn proto_fields<'a>(
    mut b: &'a [u8],
    mut f: impl FnMut(u32, u32, &'a [u8], u64) -> Res<()>,
) -> Res<()> {
    fn take_varint(b: &mut &[u8]) -> Res<u64> {
        let mut result: u64 = 0;
        let mut shift = 0u32;
        loop {
            if b.is_empty() {
                return err("geodata: truncated varint in entry");
            }
            let byte = b[0];
            *b = &b[1..];
            if shift >= 64 {
                return err("geodata: varint too long in entry");
            }
            result |= ((byte & 0x7f) as u64) << shift;
            if byte < 0x80 {
                return Ok(result);
            }
            shift += 7;
        }
    }
    while !b.is_empty() {
        let tag = take_varint(&mut b)?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 7) as u32;
        match wire {
            0 => {
                let v = take_varint(&mut b)?;
                f(field, wire, &[], v)?;
            }
            2 => {
                let len = take_varint(&mut b)? as usize;
                if len > b.len() {
                    return err("geodata: field length overflow in entry");
                }
                let (payload, rest) = b.split_at(len);
                b = rest;
                f(field, wire, payload, 0)?;
            }
            1 => {
                if b.len() < 8 {
                    return err("geodata: truncated fixed64");
                }
                let (payload, rest) = b.split_at(8);
                b = rest;
                f(field, wire, payload, 0)?;
            }
            5 => {
                if b.len() < 4 {
                    return err("geodata: truncated fixed32");
                }
                let (payload, rest) = b.split_at(4);
                b = rest;
                f(field, wire, payload, 0)?;
            }
            _ => return err(format!("geodata: unsupported wire type {wire}")),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GEOSITE / GEOIP matcher
// ---------------------------------------------------------------------------

struct GeoSiteMatcher {
    negate: bool,
    /// Domain（"+.value" 语义）与 Full（value 原样 pattern）合并的 pattern 集，
    /// 对齐 mihomo succinct matcher 的 builder.Insert 两种形态。
    patterns: DomainPatternSet,
    /// Plain 类型（子串，值原样）
    plain: Vec<Box<str>>,
    /// Regex 类型（值原样、大小写敏感，作用于已小写的 host）
    regexes: Vec<Regex>,
}

impl GeoSiteMatcher {
    /// host 已小写且非空（空 host 由调用方按 Go 语义直接判 false，连取反也不例外）。
    fn matches(&self, host: &[u8]) -> bool {
        let mut hit = self.patterns.matches(host);
        if !hit {
            for p in &self.plain {
                if contains_bytes(host, p.as_bytes()) {
                    hit = true;
                    break;
                }
            }
        }
        if !hit && !self.regexes.is_empty() {
            if let Ok(h) = std::str::from_utf8(host) {
                for re in &self.regexes {
                    if re.is_match(h) {
                        hit = true;
                        break;
                    }
                }
            }
        }
        hit != self.negate
    }
}

/// 解析 GEOSITE payload 并加载 matcher。
/// Go 语义（component/geodata/utils.go LoadGeoSiteMatcher）：
/// [!]list[@attr1@attr2...]，整体小写，list 两端 TrimSpace，
/// attr 逐个 TrimSpace+小写、空 attr 丢弃；domain 必须同时带全部 attr
/// 才保留（AND 语义，不是逗号分隔的 OR）。
fn load_geosite(data_dir: &Path, payload: &str) -> Res<GeoSiteMatcher> {
    if payload.is_empty() {
        return err("geosite: country code could not be empty");
    }
    let (negate, rest) = match payload.strip_prefix('!') {
        Some(r) => (true, r),
        None => (false, payload),
    };
    if rest.is_empty() {
        return err("geosite: country code could not be empty");
    }
    let lowered = lower_string(rest);
    let mut parts = lowered.split('@');
    let list_name = parts.next().unwrap_or("").trim().to_string();
    let attrs: Vec<String> = parts
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();
    if list_name.is_empty() {
        return err(format!("geosite: empty listname in rule: {lowered}"));
    }
    let path = geo_file_path(data_dir, "GeoSite.dat", "geosite.dat");
    let entry = load_geo_entry(&path, &list_name)?;

    let mut patterns: Vec<Vec<String>> = Vec::new();
    let mut plain: Vec<Box<str>> = Vec::new();
    let mut regexes: Vec<Regex> = Vec::new();

    proto_fields(&entry, |field, _wire, payload_bytes, _v| {
        if field != 2 {
            return Ok(()); // 只关心 repeated Domain domain = 2
        }
        let mut dtype: u64 = 0;
        let mut value: &[u8] = b"";
        let mut attr_keys: Vec<&[u8]> = Vec::new();
        proto_fields(payload_bytes, |f2, _w2, p2, v2| {
            match f2 {
                1 => dtype = v2,
                2 => value = p2,
                3 => {
                    // Attribute { string key = 1; oneof typed_value }
                    // Go BooleanMatcher 只看 key 是否存在（不看 bool 值）
                    proto_fields(p2, |f3, _w3, p3, _v3| {
                        if f3 == 1 {
                            attr_keys.push(p3);
                        }
                        Ok(())
                    })?;
                }
                _ => {}
            }
            Ok(())
        })?;
        if !attrs.is_empty() {
            let all = attrs.iter().all(|want| {
                attr_keys
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(want.as_bytes()))
            });
            if !all {
                return Ok(());
            }
        }
        let value_str =
            std::str::from_utf8(value).map_err(|_| "geosite: domain value not utf8".to_string())?;
        match dtype {
            0 => plain.push(value_str.into()), // Plain
            1 => {
                // Regex：Go 用 stdlib regexp（RE2）原样编译
                let re = Regex::new(value_str)
                    .map_err(|e| LoadError::invalid(format!("geosite regex {value_str:?}: {e}")))?;
                regexes.push(re);
            }
            2 => {
                // Domain：Go insert "+."+value
                patterns.push(valid_and_split_domain(&format!("+.{value_str}"))?);
            }
            3 => {
                // Full：Go insert value 原样（前导 '.' 即 dot-wildcard）
                patterns.push(valid_and_split_domain(value_str)?);
            }
            _ => return err(format!("geosite: unsupported domain type {dtype}")),
        }
        Ok(())
    })?;

    Ok(GeoSiteMatcher {
        negate,
        patterns: DomainPatternSet::build(patterns),
        plain,
        regexes,
    })
}

struct GeoIpMatcher {
    negate: bool,
    v4: IntervalSet<u32>,
    v6: IntervalSet<u128>,
}

impl GeoIpMatcher {
    fn matches(&self, ip: Ip) -> bool {
        let hit = match ip.fam {
            4 => self.v4.contains(ip.v as u32),
            6 => self.v6.contains(ip.v),
            _ => false,
        };
        hit != self.negate
    }
}

/// 解析 GEOIP payload（已小写、非 "lan"）并加载 matcher。
/// Go 语义：[!]country，取反在 matcher 外层；dat 中 reverse_match 字段
/// 被 mihomo 忽略，这里同样忽略。
fn load_geoip(data_dir: &Path, payload_lower: &str) -> Res<GeoIpMatcher> {
    if payload_lower.is_empty() {
        return err("geoip: country code could not be empty");
    }
    let (negate, code) = match payload_lower.strip_prefix('!') {
        Some(r) => (true, r),
        None => (false, payload_lower),
    };
    if code.is_empty() {
        return err("geoip: country code could not be empty");
    }
    let path = geo_file_path(data_dir, "GeoIP.dat", "geoip.dat");
    let entry = load_geo_entry(&path, code)?;
    let mut v4_ranges: Vec<(u32, u32)> = Vec::new();
    let mut v6_ranges: Vec<(u128, u128)> = Vec::new();
    proto_fields(&entry, |field, _wire, payload_bytes, _v| {
        if field != 2 {
            return Ok(()); // repeated CIDR cidr = 2（reverse_match=3 忽略）
        }
        let mut ip_bytes: &[u8] = b"";
        let mut prefix: u64 = 0;
        proto_fields(payload_bytes, |f2, _w2, p2, v2| {
            match f2 {
                1 => ip_bytes = p2,
                2 => prefix = v2,
                _ => {}
            }
            Ok(())
        })?;
        let ip = match ip_bytes.len() {
            4 => Ip::v4(u32::from_be_bytes(ip_bytes.try_into().unwrap())),
            16 => Ip::v6(u128::from_be_bytes(ip_bytes.try_into().unwrap())),
            n => return err(format!("geoip: invalid IP length {n}")),
        };
        let max = if ip.fam == 4 { 32 } else { 128 };
        if prefix > max {
            return err(format!("geoip: prefix {prefix} out of range"));
        }
        let (s, e) = prefix_range(ip, prefix as u8);
        if ip.fam == 4 {
            v4_ranges.push((s as u32, e as u32));
        } else {
            v6_ranges.push((s, e));
        }
        Ok(())
    })?;
    Ok(GeoIpMatcher {
        negate,
        v4: <IntervalSet<u32>>::build(v4_ranges),
        v6: <IntervalSet<u128>>::build(v6_ranges),
    })
}

/// Same-source GEO supply for the shadow gate: CIDRs for `code`
/// from the same GeoIP.dat this engine reads (seek entry, only the
/// matched entry materialised). `lan` is not a dat entry — callers
/// handle it as private ranges, mirroring mihomo.
pub fn geoip_cidrs(
    data_dir: &Path,
    code: &str,
) -> Result<Vec<(std::net::IpAddr, u8)>, String> {
    let code = code.trim().trim_start_matches('!').to_ascii_lowercase();
    if code.is_empty() {
        return Err("geoip: country code could not be empty".into());
    }
    let path = geo_file_path(data_dir, "GeoIP.dat", "geoip.dat");
    let entry = load_geo_entry(&path, &code).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    proto_fields(&entry, |field, _wire, payload_bytes, _v| {
        if field != 2 {
            return Ok(());
        }
        let mut ip_bytes: &[u8] = b"";
        let mut prefix: u64 = 0;
        proto_fields(payload_bytes, |f2, _w2, p2, v2| {
            match f2 {
                1 => ip_bytes = p2,
                2 => prefix = v2,
                _ => {}
            }
            Ok(())
        })?;
        let addr = match ip_bytes.len() {
            4 => std::net::IpAddr::V4(std::net::Ipv4Addr::from(
                <[u8; 4]>::try_from(ip_bytes).unwrap(),
            )),
            16 => std::net::IpAddr::V6(std::net::Ipv6Addr::from(
                <[u8; 16]>::try_from(ip_bytes).unwrap(),
            )),
            n => return err(format!("geoip: invalid IP length {n}")),
        };
        let max = if addr.is_ipv4() { 32 } else { 128 };
        if prefix > max {
            return err(format!("geoip: prefix {prefix} out of range"));
        }
        out.push((addr, prefix as u8));
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    Ok(out)
}

fn geo_file_path(data_dir: &Path, primary: &str, fallback: &str) -> PathBuf {
    let p = data_dir.join(primary);
    if p.exists() {
        p
    } else {
        let f = data_dir.join(fallback);
        if f.exists() {
            f
        } else {
            p // 让 open 报错时显示主文件名
        }
    }
}

// ---------------------------------------------------------------------------
// 规则解析（对齐 rules/common/base.go ParseRulePayload）
// ---------------------------------------------------------------------------

struct ParsedRule<'a> {
    tp: String,
    payload: Cow<'a, str>,
    #[allow(dead_code)]
    target: &'a str,
    params: Vec<&'a str>,
}

fn parse_rule_payload<'a>(raw: &'a str, need_target: bool) -> ParsedRule<'a> {
    // strings.Split(ruleRaw, ",") 后每段 strings.Trim(e, " ")（只去 ASCII 空格）
    let item: Vec<&str> = raw.split(',').map(|e| e.trim_matches(' ')).collect();
    let tp = upper_string(item[0]);
    let mut payload: Cow<'a, str> = Cow::Borrowed("");
    let mut target: &'a str = "";
    let mut params: Vec<&'a str> = Vec::new();
    if item.len() > 1 {
        match tp.as_str() {
            "MATCH" => {
                target = item[1];
            }
            "NOT" | "OR" | "AND" | "SUB-RULE" | "DOMAIN-REGEX" | "PROCESS-NAME-REGEX"
            | "PROCESS-PATH-REGEX" => {
                let mut end = item.len();
                if need_target {
                    target = item[end - 1];
                    end -= 1;
                }
                payload = if end - 1 == 1 {
                    Cow::Borrowed(item[1])
                } else {
                    Cow::Owned(item[1..end].join(","))
                };
            }
            _ => {
                payload = Cow::Borrowed(item[1]);
                if item.len() > 2 {
                    if need_target {
                        target = item[2];
                        if item.len() > 3 {
                            params = item[3..].to_vec();
                        }
                    } else {
                        params = item[2..].to_vec();
                    }
                }
            }
        }
    }
    ParsedRule {
        tp,
        payload,
        target,
        params,
    }
}

/// ParseParams：params 恰含 "src" => 查 srcIP（且隐含 no-resolve）；
/// "no-resolve" 与本模块匹配无关（无 DNS 解析）。
fn params_is_src(params: &[&str]) -> bool {
    params.contains(&"src")
}

/// 端口区间解析（对齐 common/utils NewUnsignedRanges[uint16]）：
/// '/' 分隔多段（原实现还把 ',' 换成 '/'，但 payload 已按逗号切分，不会出现），
/// 每段 "a" 或 "a-b"，两端 Trim "[ ]"，数值按 u64 解析后截断为 u16，
/// start>end 时交换。空或 "*" 时 Go 返回空区间，NewPort 随即报错。
fn parse_ranges(payload: &str, trunc_bits: u32) -> Res<Vec<(u64, u64)>> {
    let expected = payload.trim();
    if expected.is_empty() || expected == "*" {
        return err("range rule: empty ranges");
    }
    let list: Vec<&str> = expected.split('/').collect();
    if list.len() > 28 {
        return err("range rule: too many ranges, maximum 28");
    }
    let mask: u64 = if trunc_bits >= 64 {
        u64::MAX
    } else {
        (1u64 << trunc_bits) - 1
    };
    let mut ranges = Vec::new();
    for s in list {
        if s.is_empty() {
            continue;
        }
        let s = s.trim();
        if s.is_empty() {
            ranges.push((0, 0)); // Go newIntRange 对空串返回 [0,0]
            continue;
        }
        let status: Vec<&str> = s.split('-').collect();
        let parse_one = |t: &str| -> Res<u64> {
            let t = t.trim_matches(|c| c == '[' || c == ']' || c == ' ');
            // Go strconv.ParseUint(s, 10, 64)：允许前导 '+'，不允许空格/负号
            let digits = t.strip_prefix('+').unwrap_or(t);
            if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return err(format!("range rule: invalid range {s:?}"));
            }
            let v: u64 = digits
                .parse()
                .map_err(|_| LoadError::invalid(format!("range rule: invalid range {s:?}")))?;
            Ok(v & mask) // Go: T(val) 截断
        };
        match status.len() {
            1 => {
                let v = parse_one(status[0])?;
                ranges.push((v, v));
            }
            2 => {
                let a = parse_one(status[0])?;
                let b = parse_one(status[1])?;
                ranges.push(if a <= b { (a, b) } else { (b, a) });
            }
            _ => return err(format!("range rule: invalid range {s:?}")),
        }
    }
    if ranges.is_empty() {
        return err("range rule: empty ranges");
    }
    Ok(ranges)
}

fn parse_port_ranges(payload: &str) -> Res<Vec<(u16, u16)>> {
    Ok(parse_ranges(payload, 16)?
        .into_iter()
        .map(|(a, b)| (a as u16, b as u16))
        .collect())
}

fn ranges_contain(ranges: &[(u64, u64)], v: u64) -> bool {
    ranges.iter().any(|&(a, b)| v >= a && v <= b)
}

/// regexp2（.NET 风味）独有构造检测：环视、反向引用、原子组、条件组、
/// 字符类减法。命中即 Unsupported，整集回退 Go，绝不静默近似。
/// 扫描时跳过转义与字符类内部（减法除外）。
fn regex_dialect_unsupported(pattern: &str) -> Option<&'static str> {
    let b = pattern.as_bytes();
    let mut i = 0usize;
    let mut in_class = false;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                if i + 1 < b.len() {
                    let n = b[i + 1];
                    if !in_class && (b'1'..=b'9').contains(&n) {
                        return Some("backreference");
                    }
                    if !in_class && n == b'k' {
                        return Some("named backreference");
                    }
                    i += 2;
                    continue;
                }
                i += 1;
            }
            b'[' if !in_class => {
                in_class = true;
                i += 1;
                // 类首的 ^ 与字面 ] 不结束类
                if i < b.len() && b[i] == b'^' {
                    i += 1;
                }
                if i < b.len() && b[i] == b']' {
                    i += 1;
                }
            }
            b']' if in_class => {
                in_class = false;
                i += 1;
            }
            b'-' if in_class && i + 1 < b.len() && b[i + 1] == b'[' => {
                return Some("character class subtraction");
            }
            b'(' if !in_class => {
                let rest = &pattern[i..];
                if rest.starts_with("(?=") || rest.starts_with("(?!") {
                    return Some("lookahead");
                }
                if rest.starts_with("(?<=") || rest.starts_with("(?<!") {
                    return Some("lookbehind");
                }
                if rest.starts_with("(?>") {
                    return Some("atomic group");
                }
                if rest.starts_with("(?(") {
                    return Some("conditional group");
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn compile_regex_ignore_case(pattern: &str) -> Res<Regex> {
    // Go 用 regexp2（.NET 风味）+ IgnoreCase。独有构造整集回退；
    // 通用子集用 Rust regex (?i) 编译，编译失败同样回退（方言差异），
    // 不把 mihomo 能跑的 pattern 误判为配置错误。
    if let Some(what) = regex_dialect_unsupported(pattern) {
        return unsupported(format!(
            "regex {pattern:?}: regexp2-only construct ({what})"
        ));
    }
    Regex::new(&format!("(?i){pattern}"))
        .map_err(|e| LoadError::unsupported(format!("regex {pattern:?}: {e}")))
}

// ---------------------------------------------------------------------------
// 逻辑规则（AND/OR/NOT，可嵌套）
// ---------------------------------------------------------------------------

enum LogicNode {
    And(Vec<LogicNode>),
    Or(Vec<LogicNode>),
    Not(Box<LogicNode>),
    Leaf(SubRule),
}

enum SubRule {
    Domain(Box<str>),
    DomainSuffix(Box<str>),
    DomainKeyword(Box<str>),
    DomainRegex(Regex),
    DomainWildcard(Box<str>), // 已小写 pattern
    ProcessName(Box<str>),    // 已小写
    ProcessPath(Box<str>),
    ProcessNameRegex(Regex),
    ProcessPathRegex(Regex),
    ProcessNameWildcard(Box<str>), // 已小写 pattern
    ProcessPathWildcard(Box<str>),
    IpCidr {
        pfx: Ip,
        bits: u8,
        src: bool,
    },
    IpSuffix {
        pfx: Ip,
        bits: u8,
        src: bool,
    },
    GeoSite {
        matcher: usize,
    },
    GeoIp {
        matcher: GeoIpRef,
        src: bool,
    },
    Asn {
        asn: Box<str>,
        src: bool,
    },
    Port {
        ranges: Vec<(u16, u16)>,
        kind: PortKind,
    },
    Dscp {
        ranges: Vec<(u64, u64)>,
    },
    Uid {
        ranges: Vec<(u64, u64)>,
    },
    InType {
        types: Vec<InType>,
    },
    InUser {
        names: Vec<Box<str>>,
    },
    InName {
        names: Vec<Box<str>>,
    },
    RematchName {
        names: Vec<Box<str>>,
    },
    Network {
        udp: bool,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum PortKind {
    Dst,
    Src,
    In,
}

#[derive(Clone, Copy)]
enum GeoIpRef {
    Lan,
    Matcher(usize),
}

/// matcher 注册表：同 payload（小写后）只加载一次（对齐 Go 的 singleflight 缓存）。
struct GeoRegistry {
    geosites: Vec<GeoSiteMatcher>,
    geosite_ids: HashMap<String, usize>,
    geoips: Vec<GeoIpMatcher>,
    geoip_ids: HashMap<String, usize>,
}

impl GeoRegistry {
    fn new() -> GeoRegistry {
        GeoRegistry {
            geosites: Vec::new(),
            geosite_ids: HashMap::new(),
            geoips: Vec::new(),
            geoip_ids: HashMap::new(),
        }
    }
    fn geosite(&mut self, data_dir: &Path, payload: &str) -> Res<usize> {
        let key = lower_string(payload);
        if let Some(&id) = self.geosite_ids.get(&key) {
            return Ok(id);
        }
        let m = load_geosite(data_dir, payload)?;
        let id = self.geosites.len();
        self.geosites.push(m);
        self.geosite_ids.insert(key, id);
        Ok(id)
    }
    fn geoip(&mut self, data_dir: &Path, payload: &str) -> Res<GeoIpRef> {
        let lowered = lower_string(payload);
        if lowered == "lan" {
            return Ok(GeoIpRef::Lan);
        }
        if let Some(&id) = self.geoip_ids.get(&lowered) {
            return Ok(GeoIpRef::Matcher(id));
        }
        let m = load_geoip(data_dir, &lowered)?;
        let id = self.geoips.len();
        self.geoips.push(m);
        self.geoip_ids.insert(lowered, id);
        Ok(GeoIpRef::Matcher(id))
    }
}

/// 解析逻辑 payload：形如 ((TYPE,payload),(TYPE,payload))。
/// 对齐 rules/logic：payload 必须 '(' 开头 ')' 结尾；取最外层括号的
/// 直接子括号组为子规则（组外杂散文本被忽略；无子组时子规则为空——
/// AND 空集为真、OR 空集为假、NOT 要求恰一子规则而报错）。
fn parse_logic(tp: &str, payload: &str, data_dir: &Path, geo: &mut GeoRegistry) -> Res<LogicNode> {
    let children = logic_children(payload)?;
    let mut nodes = Vec::with_capacity(children.len());
    for child in children {
        nodes.push(parse_sub_rule(child, data_dir, geo)?);
    }
    match tp {
        "AND" => Ok(LogicNode::And(nodes)),
        "OR" => Ok(LogicNode::Or(nodes)),
        "NOT" => {
            if nodes.len() != 1 {
                return err("not rule must contain one rule");
            }
            Ok(LogicNode::Not(Box::new(nodes.into_iter().next().unwrap())))
        }
        _ => err(format!("unsupported logic type {tp}")),
    }
}

/// 返回最外层括号内直接子括号组的内部文本。
fn logic_children(payload: &str) -> Res<Vec<&str>> {
    let b = payload.as_bytes();
    if b.first() != Some(&b'(') || b.last() != Some(&b')') {
        return err("logic payload format error");
    }
    // 先做 Go format() 的括号配平校验（统计全部 '(' / ')'，含正则里的）
    let mut depth = 0i64;
    for &c in b {
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return err("logic payload: missing '('");
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return err("logic payload: missing ')'");
    }
    // 直接子组：深度从 1 进入 2 的 '(' 到回到 1 的 ')'
    let mut children = Vec::new();
    let mut depth = 0i64;
    let mut start: Option<usize> = None;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' => {
                depth += 1;
                if depth == 2 {
                    start = Some(i + 1);
                }
            }
            b')' => {
                if depth == 2 {
                    if let Some(s) = start.take() {
                        children.push(&payload[s..i]);
                    }
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    Ok(children)
}

/// IN-USER / IN-NAME / REMATCH-NAME：'/' 分隔、逐个 TrimSpace、空元素报错，
/// 匹配大小写敏感（Go 原样比较）。
fn parse_name_list(payload: &str, what: &str) -> Res<Vec<Box<str>>> {
    let mut names = Vec::new();
    for name in payload.split('/') {
        let name = name.trim();
        if name.is_empty() {
            return err(format!("{what} couldn't be empty"));
        }
        names.push(name.into());
    }
    Ok(names)
}

fn parse_in_types(payload: &str) -> Res<Vec<InType>> {
    let mut types = Vec::new();
    for tp in payload.split('/') {
        let tp = tp.trim();
        if tp.is_empty() {
            return err("in type couldn't be empty");
        }
        if upper_string(tp) == "SOCKS" {
            types.push(InType::Socks4);
            types.push(InType::Socks5);
        } else {
            match InType::from_name(tp) {
                Some(t) => types.push(t),
                None => return err(format!("unknown type: {}", upper_string(tp))),
            }
        }
    }
    Ok(types)
}

fn parse_dscp_ranges(payload: &str) -> Res<Vec<(u64, u64)>> {
    let ranges = parse_ranges(payload, 8)?;
    if ranges.iter().any(|&(_, end)| end > 63) {
        return err("DSCP couldn't be negative or exceed 63");
    }
    Ok(ranges)
}

fn parse_uid_ranges(payload: &str) -> Res<Vec<(u64, u64)>> {
    // Go: UID 规则只在 linux/android 可解析，其余平台加载报错。
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = payload;
        return unsupported("uid rule not support this platform");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        parse_ranges(payload, 32)
    }
}

fn parse_sub_rule(text: &str, data_dir: &Path, geo: &mut GeoRegistry) -> Res<LogicNode> {
    let parsed = parse_rule_payload(text, false);
    let tp = parsed.tp.as_str();
    match tp {
        "MATCH" | "SUB-RULE" => {
            return err(format!("unsupported rule type [{tp}] on logic rule"));
        }
        // RULE-SET nested in a logic rule is valid mihomo (the
        // managed script generates AND/OR/NOT over RULE-SET), but
        // this engine only evaluates RULE-SET at top level today.
        // That is a capability gap, not a malformed config: report
        // Unsupported so the caller falls back whole-set instead of
        // rejecting a config mihomo accepts.
        "RULE-SET" => {
            return unsupported(
                "RULE-SET nested in a logic rule is not evaluated yet; whole-set fallback",
            );
        }
        "" => return err(format!("[{text}] format is error")),
        _ => {}
    }
    if parsed.payload.is_empty() {
        return err(format!("missing subsequent parameters: {tp}"));
    }
    let payload: &str = &parsed.payload;
    let leaf = match tp {
        "AND" | "OR" | "NOT" => return parse_logic(tp, payload, data_dir, geo),
        "DOMAIN" => SubRule::Domain(lower_string(payload).into()),
        "DOMAIN-SUFFIX" => SubRule::DomainSuffix(lower_string(payload).into()),
        "DOMAIN-KEYWORD" => SubRule::DomainKeyword(lower_string(payload).into()),
        "DOMAIN-REGEX" => SubRule::DomainRegex(compile_regex_ignore_case(payload)?),
        "GEOSITE" => SubRule::GeoSite {
            matcher: geo.geosite(data_dir, payload)?,
        },
        "GEOIP" => SubRule::GeoIp {
            matcher: geo.geoip(data_dir, payload)?,
            src: params_is_src(&parsed.params),
        },
        "SRC-GEOIP" => SubRule::GeoIp {
            matcher: geo.geoip(data_dir, payload)?,
            src: true,
        },
        "IP-CIDR" | "IP-CIDR6" => {
            let (pfx, bits) = parse_prefix(payload)?;
            SubRule::IpCidr {
                pfx,
                bits,
                src: params_is_src(&parsed.params),
            }
        }
        "SRC-IP-CIDR" => {
            let (pfx, bits) = parse_prefix(payload)?;
            SubRule::IpCidr {
                pfx,
                bits,
                src: true,
            }
        }
        "SRC-PORT" => SubRule::Port {
            ranges: parse_port_ranges(payload)?,
            kind: PortKind::Src,
        },
        "DST-PORT" => SubRule::Port {
            ranges: parse_port_ranges(payload)?,
            kind: PortKind::Dst,
        },
        "PROCESS-NAME" => SubRule::ProcessName(lower_string(payload).into()),
        "PROCESS-PATH" => SubRule::ProcessPath(lower_string(payload).into()),
        "PROCESS-NAME-REGEX" => SubRule::ProcessNameRegex(compile_regex_ignore_case(payload)?),
        "PROCESS-PATH-REGEX" => SubRule::ProcessPathRegex(compile_regex_ignore_case(payload)?),
        "DOMAIN-WILDCARD" => SubRule::DomainWildcard(lower_string(payload).into()),
        "PROCESS-NAME-WILDCARD" => SubRule::ProcessNameWildcard(lower_string(payload).into()),
        "PROCESS-PATH-WILDCARD" => SubRule::ProcessPathWildcard(lower_string(payload).into()),
        "IP-SUFFIX" => {
            let (pfx, bits) = parse_prefix(payload)?;
            SubRule::IpSuffix {
                pfx,
                bits,
                src: params_is_src(&parsed.params),
            }
        }
        "SRC-IP-SUFFIX" => {
            let (pfx, bits) = parse_prefix(payload)?;
            SubRule::IpSuffix {
                pfx,
                bits,
                src: true,
            }
        }
        "IP-ASN" => SubRule::Asn {
            asn: payload.into(),
            src: params_is_src(&parsed.params),
        },
        "SRC-IP-ASN" => SubRule::Asn {
            asn: payload.into(),
            src: true,
        },
        "IN-PORT" => SubRule::Port {
            ranges: parse_port_ranges(payload)?,
            kind: PortKind::In,
        },
        "DSCP" => SubRule::Dscp {
            ranges: parse_dscp_ranges(payload)?,
        },
        "UID" => SubRule::Uid {
            ranges: parse_uid_ranges(payload)?,
        },
        "IN-TYPE" => SubRule::InType {
            types: parse_in_types(payload)?,
        },
        "IN-USER" => SubRule::InUser {
            names: parse_name_list(payload, "in user")?,
        },
        "IN-NAME" => SubRule::InName {
            names: parse_name_list(payload, "in name")?,
        },
        "REMATCH-NAME" => SubRule::RematchName {
            names: parse_name_list(payload, "rematch name")?,
        },
        "NETWORK" => {
            let udp = match upper_string(payload).as_str() {
                "TCP" => false,
                "UDP" => true,
                _ => return err("unsupported network type, only TCP/UDP"),
            };
            SubRule::Network { udp }
        }
        _ => return err(format!("unsupported rule type: {tp}")),
    };
    Ok(LogicNode::Leaf(leaf))
}

// ---------------------------------------------------------------------------
// 引擎：顶层规则分类索引 + 残差规则
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum RegexKind {
    Domain,
    ProcessName,
    ProcessPath,
}

/// 残差规则（无法索引、按下标升序评估）：正则与通配。
type PortRule = (u32, PortKind, Vec<(u16, u16)>);

enum ResidualRule {
    Regex(RegexKind, Regex),
    Wildcard(RegexKind, Box<str>), // pattern 已小写
}

enum LinearRule {
    Node(LogicNode),
    Match,
    SubRule(LogicNode, Box<str>),
    RuleSet(Box<str>, bool),
}

/// RULE-SET provider 的已加载形态。
enum ProviderMatcher {
    Domain(DomainPatternSet),
    IpCidr {
        v4: IntervalSet<u32>,
        v6: IntervalSet<u128>,
    },
    Classical(Box<RuleSet>),
}

impl ProviderMatcher {
    fn matches(&self, ctx: &Ctx) -> bool {
        match self {
            ProviderMatcher::Domain(set) => !ctx.host.is_empty() && set.matches(ctx.host),
            ProviderMatcher::IpCidr { v4, v6 } => match ctx.dst.fam {
                4 => v4.contains(ctx.dst.v as u32),
                6 => v6.contains(ctx.dst.v),
                _ => false,
            },
            ProviderMatcher::Classical(engine) => engine.match_ctx(ctx, 0).is_some(),
        }
    }
}

impl std::fmt::Debug for RuleSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleSet")
            .field("rule_count", &self.rule_count)
            .finish_non_exhaustive()
    }
}

pub struct RuleSet {
    domain_index: StrIndex,
    suffix_index: StrIndex,
    process_index: StrIndex,
    process_path_index: StrIndex,
    keyword_ac: Option<AhoCorasick>,
    keyword_idx: Vec<u32>, // pattern_id -> 规则下标
    /// (规则下标, 是否 src, 区间) 按下标升序
    port_rules: Vec<PortRule>,
    network_min: [u32; 2], // [tcp, udp] 最小下标，u32::MAX 无
    match_min: u32,
    cidr_dst4: SegIndex<u64>,
    cidr_dst6: SegIndex<u128>,
    cidr_src4: SegIndex<u64>,
    cidr_src6: SegIndex<u128>,
    /// 以下均按规则下标升序，评估时以当前最优下标剪枝
    regex_rules: Vec<(u32, ResidualRule)>,
    geosite_rules: Vec<(u32, usize)>,
    geoip_rules: Vec<(u32, GeoIpRef, bool)>, // (下标, matcher, src)
    logic_rules: Vec<(u32, LogicNode)>,
    /// 逻辑子规则形态的顶层规则（新类型统一走 SubRule 评估）
    leaf_rules: Vec<(u32, SubRule)>,
    /// (下标, 条件, 子规则集名)
    sub_rule_rules: Vec<(u32, LogicNode, Box<str>)>,
    /// (下标, provider 名, src)
    rule_set_rules: Vec<(u32, Box<str>, bool)>,
    geo: GeoRegistry,
    asn_db: Option<mmdb::AsnDb>,
    sub_sets: Vec<(Box<str>, RuleSet)>,
    providers: Vec<(Box<str>, ProviderMatcher)>,
    targets: Vec<Box<str>>,
    /// 子规则集专用：逐条线性评估节点（PASS-RULE 跳过语义需要逐条判定，
    /// 索引只给最小下标无法反推）。顶层集为空。
    linear: Vec<LinearRule>,
    has_pass_rule: bool,
    rule_count: usize,
    warnings: Vec<String>,
}

struct EngineBuilder {
    domain_items: Vec<(String, u32)>,
    suffix_items: Vec<(String, u32)>,
    process_items: Vec<(String, u32)>,
    process_path_items: Vec<(String, u32)>,
    keyword_patterns: Vec<String>,
    keyword_idx: Vec<u32>,
    port_rules: Vec<PortRule>,
    network_min: [u32; 2],
    match_min: u32,
    cidr_dst4: Vec<(u32, u32, u32)>,
    cidr_dst6: Vec<(u128, u128, u32)>,
    cidr_src4: Vec<(u32, u32, u32)>,
    cidr_src6: Vec<(u128, u128, u32)>,
    regex_rules: Vec<(u32, ResidualRule)>,
    geosite_rules: Vec<(u32, usize)>,
    geoip_rules: Vec<(u32, GeoIpRef, bool)>,
    logic_rules: Vec<(u32, LogicNode)>,
    leaf_rules: Vec<(u32, SubRule)>,
    sub_rule_rules: Vec<(u32, LogicNode, Box<str>)>,
    rule_set_rules: Vec<(u32, Box<str>, bool)>,
    geo: GeoRegistry,
    needs_asn: bool,
    warnings: Vec<String>,
}

impl EngineBuilder {
    fn new() -> EngineBuilder {
        EngineBuilder {
            domain_items: Vec::new(),
            suffix_items: Vec::new(),
            process_items: Vec::new(),
            process_path_items: Vec::new(),
            keyword_patterns: Vec::new(),
            keyword_idx: Vec::new(),
            port_rules: Vec::new(),
            network_min: [u32::MAX; 2],
            match_min: u32::MAX,
            cidr_dst4: Vec::new(),
            cidr_dst6: Vec::new(),
            cidr_src4: Vec::new(),
            cidr_src6: Vec::new(),
            regex_rules: Vec::new(),
            geosite_rules: Vec::new(),
            geoip_rules: Vec::new(),
            logic_rules: Vec::new(),
            leaf_rules: Vec::new(),
            sub_rule_rules: Vec::new(),
            rule_set_rules: Vec::new(),
            geo: GeoRegistry::new(),
            needs_asn: false,
            warnings: Vec::new(),
        }
    }

    fn add_cidr(&mut self, idx: u32, pfx: Ip, bits: u8, src: bool) {
        let (s, e) = prefix_range(pfx, bits);
        match (src, pfx.fam) {
            (false, 4) => self.cidr_dst4.push((s as u32, e as u32, idx)),
            (false, _) => self.cidr_dst6.push((s, e, idx)),
            (true, 4) => self.cidr_src4.push((s as u32, e as u32, idx)),
            (true, _) => self.cidr_src6.push((s, e, idx)),
        }
    }

    fn add_rule(&mut self, idx: u32, raw: &str, data_dir: &Path, need_target: bool) -> Res<()> {
        let parsed = parse_rule_payload(raw, need_target);
        let tp = parsed.tp.as_str();
        if tp != "MATCH" && parsed.payload.is_empty() {
            return err(format!(
                "rule {idx} {raw:?}: missing subsequent parameters: {tp}"
            ));
        }
        let payload: &str = &parsed.payload;
        match tp {
            "DOMAIN" => self.domain_items.push((lower_string(payload), idx)),
            "DOMAIN-SUFFIX" => self.suffix_items.push((lower_string(payload), idx)),
            "DOMAIN-KEYWORD" => {
                self.keyword_patterns.push(lower_string(payload));
                self.keyword_idx.push(idx);
            }
            "DOMAIN-REGEX" => self.regex_rules.push((
                idx,
                ResidualRule::Regex(RegexKind::Domain, compile_regex_ignore_case(payload)?),
            )),
            "DOMAIN-WILDCARD" => self.regex_rules.push((
                idx,
                ResidualRule::Wildcard(RegexKind::Domain, lower_string(payload).into()),
            )),
            "GEOSITE" => {
                let m = self.geo.geosite(data_dir, payload)?;
                self.geosite_rules.push((idx, m));
            }
            "GEOIP" => {
                let m = self.geo.geoip(data_dir, payload)?;
                self.geoip_rules
                    .push((idx, m, params_is_src(&parsed.params)));
            }
            "SRC-GEOIP" => {
                let m = self.geo.geoip(data_dir, payload)?;
                self.geoip_rules.push((idx, m, true));
            }
            "IP-CIDR" | "IP-CIDR6" => {
                let (pfx, bits) = parse_prefix(payload).map_err(|e: LoadError| LoadError {
                    kind: e.kind,
                    message: format!("rule {idx} {raw:?}: {}", e.message),
                })?;
                self.add_cidr(idx, pfx, bits, params_is_src(&parsed.params));
            }
            "SRC-IP-CIDR" => {
                let (pfx, bits) = parse_prefix(payload).map_err(|e: LoadError| LoadError {
                    kind: e.kind,
                    message: format!("rule {idx} {raw:?}: {}", e.message),
                })?;
                self.add_cidr(idx, pfx, bits, true);
            }
            "SRC-PORT" => self
                .port_rules
                .push((idx, PortKind::Src, parse_port_ranges(payload)?)),
            "DST-PORT" => self
                .port_rules
                .push((idx, PortKind::Dst, parse_port_ranges(payload)?)),
            "IN-PORT" => self
                .port_rules
                .push((idx, PortKind::In, parse_port_ranges(payload)?)),
            "PROCESS-NAME" => self.process_items.push((lower_string(payload), idx)),
            "PROCESS-PATH" => self.process_path_items.push((lower_string(payload), idx)),
            "PROCESS-NAME-REGEX" => self.regex_rules.push((
                idx,
                ResidualRule::Regex(RegexKind::ProcessName, compile_regex_ignore_case(payload)?),
            )),
            "PROCESS-PATH-REGEX" => self.regex_rules.push((
                idx,
                ResidualRule::Regex(RegexKind::ProcessPath, compile_regex_ignore_case(payload)?),
            )),
            "PROCESS-NAME-WILDCARD" => self.regex_rules.push((
                idx,
                ResidualRule::Wildcard(RegexKind::ProcessName, lower_string(payload).into()),
            )),
            "PROCESS-PATH-WILDCARD" => self.regex_rules.push((
                idx,
                ResidualRule::Wildcard(RegexKind::ProcessPath, lower_string(payload).into()),
            )),
            "NETWORK" => {
                let udp = match upper_string(payload).as_str() {
                    "TCP" => false,
                    "UDP" => true,
                    _ => return err(format!("rule {idx} {raw:?}: unsupported network type")),
                };
                let slot = &mut self.network_min[udp as usize];
                *slot = (*slot).min(idx);
            }
            "AND" | "OR" | "NOT" => {
                let node =
                    parse_logic(tp, payload, data_dir, &mut self.geo).map_err(|e: LoadError| {
                        LoadError {
                            kind: e.kind,
                            message: format!("rule {idx} {raw:?}: {}", e.message),
                        }
                    })?;
                self.logic_rules.push((idx, node));
            }
            "IP-SUFFIX" | "SRC-IP-SUFFIX" | "IP-ASN" | "SRC-IP-ASN" | "DSCP" | "UID"
            | "IN-TYPE" | "IN-USER" | "IN-NAME" | "REMATCH-NAME" => {
                if tp.contains("ASN") {
                    self.needs_asn = true;
                }
                // 复用子规则解析（needTarget=false 时 params 位置与顶层不同，
                // 故按顶层 params 重组文本再解析）
                let mut text = format!("{tp},{payload}");
                for param in &parsed.params {
                    text.push(',');
                    text.push_str(param);
                }
                match parse_sub_rule(&text, data_dir, &mut self.geo)? {
                    LogicNode::Leaf(leaf) => self.leaf_rules.push((idx, leaf)),
                    _ => return err(format!("rule {idx} {raw:?}: unexpected logic node")),
                }
            }
            "SUB-RULE" => {
                // payload 是带括号的条件规则 "(...)"，target 是子规则集名
                let cond = parse_sub_rule_condition(payload, data_dir, &mut self.geo).map_err(
                    |e: LoadError| LoadError {
                        kind: e.kind,
                        message: format!("rule {idx} {raw:?}: {}", e.message),
                    },
                )?;
                self.sub_rule_rules.push((idx, cond, parsed.target.into()));
            }
            "RULE-SET" => {
                self.rule_set_rules
                    .push((idx, payload.into(), params_is_src(&parsed.params)));
            }
            "MATCH" => {
                self.match_min = self.match_min.min(idx);
            }
            _ => return unsupported(format!("rule {idx} {raw:?}: unsupported rule type: {tp}")),
        }
        Ok(())
    }

    fn finish(self, rule_count: usize, targets: Vec<Box<str>>) -> Res<RuleSet> {
        let keyword_ac = if self.keyword_patterns.is_empty() {
            None
        } else {
            Some(
                AhoCorasick::new(&self.keyword_patterns)
                    .map_err(|e| LoadError::invalid(format!("keyword automaton: {e}")))?,
            )
        };
        Ok(RuleSet {
            domain_index: StrIndex::build(self.domain_items),
            suffix_index: StrIndex::build(self.suffix_items),
            process_index: StrIndex::build(self.process_items),
            process_path_index: StrIndex::build(self.process_path_items),
            keyword_ac,
            keyword_idx: self.keyword_idx,
            port_rules: self.port_rules,
            network_min: self.network_min,
            match_min: self.match_min,
            cidr_dst4: <SegIndex<u64>>::build(&self.cidr_dst4),
            cidr_dst6: <SegIndex<u128>>::build(&self.cidr_dst6),
            cidr_src4: <SegIndex<u64>>::build(&self.cidr_src4),
            cidr_src6: <SegIndex<u128>>::build(&self.cidr_src6),
            regex_rules: self.regex_rules,
            geosite_rules: self.geosite_rules,
            geoip_rules: self.geoip_rules,
            logic_rules: self.logic_rules,
            leaf_rules: self.leaf_rules,
            sub_rule_rules: self.sub_rule_rules,
            rule_set_rules: self.rule_set_rules,
            geo: self.geo,
            asn_db: None,
            sub_sets: Vec::new(),
            providers: Vec::new(),
            targets,
            linear: Vec::new(),
            has_pass_rule: false,
            rule_count,
            warnings: self.warnings,
        })
    }
}

/// 子规则集逐条节点：与 add_rule 同源解析，保证语义一致。
/// SUB-RULE 条件：mihomo 要求 "(条件规则)" 一层括号，内层恰一条规则
/// （可以是 AND/OR/NOT 逻辑规则）。
fn parse_sub_rule_condition(
    payload: &str,
    data_dir: &Path,
    geo: &mut GeoRegistry,
) -> Res<LogicNode> {
    let p = payload.trim();
    if !(p.starts_with('(') && p.ends_with(')') && p.len() >= 2) {
        return err("sub-rule payload format error: condition must be parenthesized");
    }
    parse_sub_rule(&p[1..p.len() - 1], data_dir, geo)
}

fn build_linear(rules: &[String], data_dir: &Path, geo: &mut GeoRegistry) -> Res<Vec<LinearRule>> {
    let mut out = Vec::with_capacity(rules.len());
    for raw in rules {
        let parsed = parse_rule_payload(raw, true);
        let node = match parsed.tp.as_str() {
            "MATCH" => LinearRule::Match,
            "SUB-RULE" => LinearRule::SubRule(
                parse_sub_rule_condition(&parsed.payload, data_dir, geo)?,
                parsed.target.into(),
            ),
            "RULE-SET" => LinearRule::RuleSet(parsed.payload.into(), params_is_src(&parsed.params)),
            _ => {
                let mut text = format!("{},{}", parsed.tp, parsed.payload);
                for param in &parsed.params {
                    text.push(',');
                    text.push_str(param);
                }
                LinearRule::Node(parse_sub_rule(&text, data_dir, geo)?)
            }
        };
        out.push(node);
    }
    Ok(out)
}

fn build_engine(rules: &[String], data_dir: &Path, linear: bool) -> Res<(RuleSet, bool)> {
    let mut builder = EngineBuilder::new();
    let mut targets: Vec<Box<str>> = Vec::with_capacity(rules.len());
    for (i, raw) in rules.iter().enumerate() {
        let parsed = parse_rule_payload(raw, true);
        targets.push(parsed.target.into());
        builder.add_rule(i as u32, raw, data_dir, true)?;
    }
    let needs_asn = builder.needs_asn
        || logic_needs_asn(&builder.logic_rules)
        || builder
            .sub_rule_rules
            .iter()
            .any(|(_, c, _)| node_needs_asn(c));
    let mut engine = builder.finish(rules.len(), targets)?;
    engine.has_pass_rule = engine.targets.iter().any(|t| t.as_ref() == "PASS-RULE");
    if linear {
        engine.linear = build_linear(rules, data_dir, &mut engine.geo)?;
    }
    Ok((engine, needs_asn))
}

fn node_needs_asn(node: &LogicNode) -> bool {
    match node {
        LogicNode::And(c) | LogicNode::Or(c) => c.iter().any(node_needs_asn),
        LogicNode::Not(c) => node_needs_asn(c),
        LogicNode::Leaf(SubRule::Asn { .. }) => true,
        LogicNode::Leaf(_) => false,
    }
}

fn logic_needs_asn(rules: &[(u32, LogicNode)]) -> bool {
    rules.iter().any(|(_, n)| node_needs_asn(n))
}

// ---------------------------------------------------------------------------
// 匹配
// ---------------------------------------------------------------------------

/// IP-SUFFIX：比较地址低 bits 位（Go 按字节切片尾部比较；
/// 族长度不同恒 false，4in6 长度 16 与 v4 前缀不匹配）。
fn ip_suffix_match(pfx: Ip, bits: u8, ip: Ip) -> bool {
    if !ip.is_valid() || pfx.fam != ip.fam {
        return false;
    }
    if bits == 0 {
        return true;
    }
    let mask: u128 = if bits >= 128 {
        u128::MAX
    } else {
        (1u128 << bits) - 1
    };
    (pfx.v & mask) == (ip.v & mask)
}

struct Ctx<'a> {
    host: &'a [u8],      // 已小写
    proc_name: &'a [u8], // 已小写
    proc_path: &'a [u8], // 已小写
    in_name: &'a str,
    in_user: &'a str,
    rematch_name: &'a str,
    in_type: InType,
    dst: Ip,
    src: Ip,
    dst_port: u16,
    src_port: u16,
    in_port: u16,
    dscp: Option<u8>,
    uid: Option<u32>,
    udp: bool,
}

impl<'a> Ctx<'a> {
    fn swapped(&self) -> Ctx<'a> {
        // RULE-SET src 模式：Go SwapSrcDst 交换 IP 与端口
        Ctx {
            dst: self.src,
            src: self.dst,
            dst_port: self.src_port,
            src_port: self.dst_port,
            ..*self
        }
    }
}

impl RuleSet {
    fn geoip_match(&self, m: GeoIpRef, ip: Ip) -> bool {
        if !ip.is_valid() {
            return false; // Go: IP 无效直接 false，取反也不例外
        }
        match m {
            GeoIpRef::Lan => is_lan(ip),
            GeoIpRef::Matcher(id) => self.geo.geoips[id].matches(ip),
        }
    }

    fn eval_logic(&self, node: &LogicNode, ctx: &Ctx) -> bool {
        match node {
            LogicNode::And(children) => children.iter().all(|c| self.eval_logic(c, ctx)),
            LogicNode::Or(children) => children.iter().any(|c| self.eval_logic(c, ctx)),
            LogicNode::Not(child) => !self.eval_logic(child, ctx),
            LogicNode::Leaf(rule) => self.eval_sub(rule, ctx),
        }
    }

    fn eval_sub(&self, rule: &SubRule, ctx: &Ctx) -> bool {
        match rule {
            SubRule::Domain(d) => ctx.host == d.as_bytes(),
            SubRule::DomainSuffix(s) => {
                let s = s.as_bytes();
                ctx.host == s
                    || (ctx.host.len() > s.len()
                        && ctx.host[ctx.host.len() - s.len() - 1] == b'.'
                        && &ctx.host[ctx.host.len() - s.len()..] == s)
            }
            SubRule::DomainKeyword(k) => contains_bytes(ctx.host, k.as_bytes()),
            SubRule::DomainRegex(re) => std::str::from_utf8(ctx.host)
                .map(|h| re.is_match(h))
                .unwrap_or(false),
            SubRule::ProcessName(p) => ctx.proc_name == p.as_bytes(),
            SubRule::ProcessPath(p) => ctx.proc_path == p.as_bytes(),
            SubRule::ProcessNameRegex(re) => std::str::from_utf8(ctx.proc_name)
                .map(|h| re.is_match(h))
                .unwrap_or(false),
            SubRule::ProcessPathRegex(re) => std::str::from_utf8(ctx.proc_path)
                .map(|h| re.is_match(h))
                .unwrap_or(false),
            SubRule::IpCidr { pfx, bits, src } => {
                prefix_contains(*pfx, *bits, if *src { ctx.src } else { ctx.dst })
            }
            SubRule::GeoSite { matcher } => {
                !ctx.host.is_empty() && self.geo.geosites[*matcher].matches(ctx.host)
            }
            SubRule::GeoIp { matcher, src } => {
                self.geoip_match(*matcher, if *src { ctx.src } else { ctx.dst })
            }
            SubRule::Port { ranges, kind } => {
                let port = match kind {
                    PortKind::Dst => ctx.dst_port,
                    PortKind::Src => ctx.src_port,
                    PortKind::In => ctx.in_port,
                };
                ranges.iter().any(|&(a, b)| port >= a && port <= b)
            }
            SubRule::DomainWildcard(pat) => wildcard_match(pat.as_bytes(), ctx.host),
            SubRule::ProcessNameWildcard(pat) => wildcard_match(pat.as_bytes(), ctx.proc_name),
            SubRule::ProcessPathWildcard(pat) => wildcard_match(pat.as_bytes(), ctx.proc_path),
            SubRule::IpSuffix { pfx, bits, src } => {
                ip_suffix_match(*pfx, *bits, if *src { ctx.src } else { ctx.dst })
            }
            SubRule::Asn { asn, src } => {
                let ip = if *src { ctx.src } else { ctx.dst };
                if !ip.is_valid() {
                    false
                } else {
                    match &self.asn_db {
                        Some(db) => db.lookup_asn(ip).as_deref() == Some(asn.as_ref()),
                        None => false,
                    }
                }
            }
            SubRule::Dscp { ranges } => ctx.dscp.is_some_and(|d| ranges_contain(ranges, d as u64)),
            SubRule::Uid { ranges } => matches!(ctx.uid, Some(u) if u != 0 && ranges_contain(ranges, u as u64)),
            SubRule::InType { types } => types.contains(&ctx.in_type),
            SubRule::InUser { names } => names.iter().any(|n| n.as_ref() == ctx.in_user),
            SubRule::InName { names } => names.iter().any(|n| n.as_ref() == ctx.in_name),
            SubRule::RematchName { names } => names.iter().any(|n| n.as_ref() == ctx.rematch_name),
            SubRule::Network { udp } => *udp == ctx.udp,
        }
    }

    /// 首命中：(规则下标, target)。SUB-RULE 命中的 target 为内层规则的
    /// adapter（与 mihomo 一致），下标为 SUB-RULE 规则本身。
    fn match_ctx<'s>(&'s self, ctx: &Ctx, depth: u32) -> Option<(u32, &'s str)> {
        let mut best: u32 = u32::MAX;
        let mut best_target: Option<&'s str> = None;
        let consider = |cand: Option<u32>, best: &mut u32| {
            if let Some(c) = cand {
                if c < *best {
                    *best = c;
                }
            }
        };

        if !ctx.host.is_empty() {
            consider(self.domain_index.get(ctx.host), &mut best);
            let suffix_index = &self.suffix_index;
            let mut suffix_best = u32::MAX;
            suffix_candidates(ctx.host, |cand| {
                if let Some(c) = suffix_index.get(cand) {
                    if c < suffix_best {
                        suffix_best = c;
                    }
                }
                suffix_best == 0
            });
            if suffix_best != u32::MAX {
                consider(Some(suffix_best), &mut best);
            }
            if let Some(ac) = &self.keyword_ac {
                let mut kw_best = u32::MAX;
                for m in ac.find_overlapping_iter(ctx.host) {
                    let c = self.keyword_idx[m.pattern().as_usize()];
                    if c < kw_best {
                        kw_best = c;
                        if kw_best == 0 {
                            break;
                        }
                    }
                }
                if kw_best != u32::MAX {
                    consider(Some(kw_best), &mut best);
                }
            }
        }
        consider(self.process_index.get(ctx.proc_name), &mut best);
        consider(self.process_path_index.get(ctx.proc_path), &mut best);
        let net = self.network_min[ctx.udp as usize];
        if net != u32::MAX {
            consider(Some(net), &mut best);
        }
        if self.match_min != u32::MAX {
            consider(Some(self.match_min), &mut best);
        }
        match ctx.dst.fam {
            4 => consider(self.cidr_dst4.query(ctx.dst.v as u32), &mut best),
            6 => consider(self.cidr_dst6.query(ctx.dst.v), &mut best),
            _ => {}
        }
        match ctx.src.fam {
            4 => consider(self.cidr_src4.query(ctx.src.v as u32), &mut best),
            6 => consider(self.cidr_src6.query(ctx.src.v), &mut best),
            _ => {}
        }
        for (idx, kind, ranges) in &self.port_rules {
            if *idx >= best {
                break;
            }
            let port = match kind {
                PortKind::Dst => ctx.dst_port,
                PortKind::Src => ctx.src_port,
                PortKind::In => ctx.in_port,
            };
            if ranges.iter().any(|&(a, b)| port >= a && port <= b) {
                best = *idx;
                break;
            }
        }
        // 正则/通配残差（升序，剪枝；空 host 也要评估，如 DOMAIN-WILDCARD,*）
        for (idx, rule) in &self.regex_rules {
            if *idx >= best {
                break;
            }
            let hit = match rule {
                ResidualRule::Regex(kind, re) => {
                    let target = match kind {
                        RegexKind::Domain => ctx.host,
                        RegexKind::ProcessName => ctx.proc_name,
                        RegexKind::ProcessPath => ctx.proc_path,
                    };
                    std::str::from_utf8(target)
                        .map(|t| re.is_match(t))
                        .unwrap_or(false)
                }
                ResidualRule::Wildcard(kind, pat) => {
                    let target = match kind {
                        RegexKind::Domain => ctx.host,
                        RegexKind::ProcessName => ctx.proc_name,
                        RegexKind::ProcessPath => ctx.proc_path,
                    };
                    wildcard_match(pat.as_bytes(), target)
                }
            };
            if hit {
                best = *idx;
                break;
            }
        }
        if !ctx.host.is_empty() {
            for (idx, matcher) in &self.geosite_rules {
                if *idx >= best {
                    break;
                }
                if self.geo.geosites[*matcher].matches(ctx.host) {
                    best = *idx;
                    break;
                }
            }
        }
        for (idx, matcher, src) in &self.geoip_rules {
            if *idx >= best {
                break;
            }
            if self.geoip_match(*matcher, if *src { ctx.src } else { ctx.dst }) {
                best = *idx;
                break;
            }
        }
        for (idx, node) in &self.logic_rules {
            if *idx >= best {
                break;
            }
            if self.eval_logic(node, ctx) {
                best = *idx;
                break;
            }
        }
        for (idx, leaf) in &self.leaf_rules {
            if *idx >= best {
                break;
            }
            if self.eval_sub(leaf, ctx) {
                best = *idx;
                break;
            }
        }
        for (idx, name, src) in &self.rule_set_rules {
            if *idx >= best {
                break;
            }
            if let Some((_, provider)) = self.providers.iter().find(|(n, _)| n == name) {
                let hit = if *src {
                    provider.matches(&ctx.swapped())
                } else {
                    provider.matches(ctx)
                };
                if hit {
                    best = *idx;
                    break;
                }
            }
        }
        // SUB-RULE：条件命中后进命名子集顺序匹配；内层 PASS-RULE 继续找；
        // 子集无命中则本规则不命中（与 mihomo matchSubRules 一致）。
        if depth < 128 {
            for (idx, cond, set_name) in &self.sub_rule_rules {
                if *idx >= best {
                    break;
                }
                if !self.eval_logic(cond, ctx) {
                    continue;
                }
                if let Some((_, set)) = self.sub_sets.iter().find(|(n, _)| n == set_name) {
                    if let Some(target) = set.match_sub_set(ctx, depth + 1) {
                        best = *idx;
                        best_target = Some(target);
                        break;
                    }
                }
            }
        }

        if best == u32::MAX {
            None
        } else {
            let target = best_target.unwrap_or_else(|| {
                self.targets
                    .get(best as usize)
                    .map(|t| t.as_ref())
                    .unwrap_or("")
            });
            Some((best, target))
        }
    }

    /// 子规则集内部匹配：顺序首命中，adapter 为 PASS-RULE 时继续找下一条
    /// （mihomo matchSubRules 语义；CheckPassRule 自定义名单不在本模块范围）。
    fn match_sub_set<'s>(&'s self, ctx: &Ctx, depth: u32) -> Option<&'s str> {
        if !self.has_pass_rule {
            return self.match_ctx(ctx, depth).map(|(_, t)| t);
        }
        for idx in 0..self.rule_count as u32 {
            if let Some(target) = self.match_single(idx, ctx, depth) {
                if target != "PASS-RULE" {
                    return Some(target);
                }
            }
        }
        None
    }

    /// 只评估下标为 idx 的单条规则（子集线性节点），命中返回其 target。
    fn match_single<'s>(&'s self, idx: u32, ctx: &Ctx, depth: u32) -> Option<&'s str> {
        let node = self.linear.get(idx as usize)?;
        let hit_target: Option<&'s str> = match node {
            LinearRule::Match => Some(self.targets[idx as usize].as_ref()),
            LinearRule::Node(n) => {
                if self.eval_logic(n, ctx) {
                    Some(self.targets[idx as usize].as_ref())
                } else {
                    None
                }
            }
            LinearRule::RuleSet(name, src) => {
                let provider = self.providers.iter().find(|(n, _)| n == name)?;
                let hit = if *src {
                    provider.1.matches(&ctx.swapped())
                } else {
                    provider.1.matches(ctx)
                };
                if hit {
                    Some(self.targets[idx as usize].as_ref())
                } else {
                    None
                }
            }
            LinearRule::SubRule(cond, set_name) => {
                if depth >= 128 || !self.eval_logic(cond, ctx) {
                    None
                } else {
                    let set = self.sub_sets.iter().find(|(n, _)| n == set_name)?;
                    set.1.match_sub_set(ctx, depth + 1)
                }
            }
        };
        hit_target
    }

    /// Load a rule set. `rules` are mihomo rule strings
    /// (`TYPE,payload,target[,params]`).
    pub fn load(rules: &[String], opts: &LoadOptions) -> Res<RuleSet> {
        let (mut engine, needs_asn) = build_engine(rules, &opts.data_dir, false)?;
        engine.load_aux(opts, needs_asn, 0)?;
        Ok(engine)
    }

    fn load_aux(&mut self, opts: &LoadOptions, needs_asn: bool, depth: u32) -> Res<()> {
        if depth > 16 {
            return unsupported("sub-rule nesting too deep (possible cycle)");
        }
        for (name, spec) in &opts.providers {
            let matcher = load_provider(spec, &opts.data_dir, &mut self.warnings)?;
            self.providers.push((name.as_str().into(), matcher));
        }
        // RULE-SET 引用了未提供的 provider：Go 静默不命中；
        // 本模块按 Unsupported 整集回退，绝不静默错配。
        for (_, name, _) in &self.rule_set_rules {
            if !self.providers.iter().any(|(n, _)| n == name) {
                return unsupported(format!("rule provider {name:?} not supplied by host"));
            }
        }
        // 子规则集各自持有引用（可嵌套/互引），只构建实际引用的集合，
        // 深度上限防环。子集通常很小，重复构建成本可接受。
        let mut referenced: Vec<&str> = self
            .sub_rule_rules
            .iter()
            .map(|(_, _, n)| n.as_ref())
            .collect();
        for node in &self.linear {
            if let LinearRule::SubRule(_, n) = node {
                referenced.push(n.as_ref());
            }
        }
        referenced.sort_unstable();
        referenced.dedup();
        for name in referenced {
            let Some((_, set_rules)) = opts.sub_rules.iter().find(|(n, _)| n == name) else {
                // Go 对缺失子集静默不命中；本模块整集回退，绝不静默错配。
                return unsupported(format!("sub-rule set {name:?} not supplied by host"));
            };
            let (mut set, set_needs_asn) = build_engine(set_rules, &opts.data_dir, true)?;
            set.load_aux(opts, set_needs_asn, depth + 1)?;
            for w in &set.warnings {
                if !self.warnings.contains(w) {
                    self.warnings.push(w.clone());
                }
            }
            self.sub_sets.push((name.into(), set));
        }
        if needs_asn && self.asn_db.is_none() {
            self.asn_db = Some(mmdb::AsnDb::load(&opts.data_dir)?);
        }
        Ok(())
    }

    pub fn rule_count(&self) -> usize {
        self.rule_count
    }

    /// Non-fatal load warnings (skipped provider lines, mirroring
    /// mihomo's warn-and-skip behavior for rule providers).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Classify one connection; first hit wins.
    pub fn match_query<'s>(&'s self, q: &Query) -> Option<Match<'s>> {
        let host = lower_cow(q.host);
        let proc_name = lower_cow(q.process);
        let proc_path = lower_cow(q.process_path);
        let ctx = Ctx {
            host: host.as_bytes(),
            proc_name: proc_name.as_bytes(),
            proc_path: proc_path.as_bytes(),
            in_name: q.in_name,
            in_user: q.in_user,
            rematch_name: q.rematch_name,
            in_type: q.in_type,
            dst: q.dst_ip.map(Ip::from).unwrap_or(Ip::INVALID),
            src: q.src_ip.map(Ip::from).unwrap_or(Ip::INVALID),
            dst_port: q.dst_port,
            src_port: q.src_port,
            in_port: q.in_port,
            dscp: q.dscp,
            uid: q.uid,
            udp: q.udp,
        };
        self.match_ctx(&ctx, 0)
            .map(|(index, target)| Match { index, target })
    }
}

fn is_known_rule_type(tp: &str) -> bool {
    matches!(
        tp,
        "DOMAIN"
            | "DOMAIN-SUFFIX"
            | "DOMAIN-KEYWORD"
            | "DOMAIN-REGEX"
            | "DOMAIN-WILDCARD"
            | "GEOSITE"
            | "GEOIP"
            | "SRC-GEOIP"
            | "IP-ASN"
            | "SRC-IP-ASN"
            | "IP-CIDR"
            | "IP-CIDR6"
            | "SRC-IP-CIDR"
            | "IP-SUFFIX"
            | "SRC-IP-SUFFIX"
            | "SRC-PORT"
            | "DST-PORT"
            | "IN-PORT"
            | "DSCP"
            | "PROCESS-NAME"
            | "PROCESS-PATH"
            | "PROCESS-NAME-REGEX"
            | "PROCESS-PATH-REGEX"
            | "PROCESS-NAME-WILDCARD"
            | "PROCESS-PATH-WILDCARD"
            | "NETWORK"
            | "UID"
            | "IN-TYPE"
            | "IN-USER"
            | "IN-NAME"
            | "REMATCH-NAME"
            | "SUB-RULE"
            | "AND"
            | "OR"
            | "NOT"
            | "RULE-SET"
            | "MATCH"
    )
}

fn load_provider(
    spec: &ProviderSpec,
    data_dir: &Path,
    warnings: &mut Vec<String>,
) -> Res<ProviderMatcher> {
    match spec.behavior {
        ProviderBehavior::Domain => {
            let mut patterns = Vec::new();
            for line in &spec.payload {
                if line.contains('/') {
                    warnings.push(format!("skip invalid domain from rule provider: {line:?}"));
                    continue;
                }
                match valid_and_split_domain(line) {
                    Ok(parts) => patterns.push(parts),
                    Err(e) => warnings.push(format!(
                        "skip invalid domain from rule provider: {}",
                        e.message
                    )),
                }
            }
            Ok(ProviderMatcher::Domain(DomainPatternSet::build(patterns)))
        }
        ProviderBehavior::IpCidr => {
            let mut v4: Vec<(u32, u32)> = Vec::new();
            let mut v6: Vec<(u128, u128)> = Vec::new();
            for line in &spec.payload {
                match parse_prefix(line) {
                    Ok((pfx, bits)) => {
                        let (s, e) = prefix_range(pfx, bits);
                        if pfx.fam == 4 {
                            v4.push((s as u32, e as u32));
                        } else {
                            v6.push((s, e));
                        }
                    }
                    Err(_) => warnings.push(format!("invalid Ipcidr:[{line}]")),
                }
            }
            Ok(ProviderMatcher::IpCidr {
                v4: <IntervalSet<u32>>::build(v4),
                v6: <IntervalSet<u128>>::build(v6),
            })
        }
        ProviderBehavior::Classical => {
            let mut builder = EngineBuilder::new();
            let mut targets: Vec<Box<str>> = Vec::new();
            for (i, line) in spec.payload.iter().enumerate() {
                let parsed = parse_rule_payload(line, false);
                match parsed.tp.as_str() {
                    "MATCH" | "RULE-SET" | "SUB-RULE" => {
                        warnings.push(format!(
                            "parse classical rule [{line}] error: unsupported rule type on classical rule-set: {}",
                            parsed.tp
                        ));
                        targets.push("".into());
                        continue;
                    }
                    _ => {}
                }
                targets.push("".into());
                if !is_known_rule_type(&parsed.tp) {
                    // Go classical Insert 对未知类型 warn 跳过
                    warnings.push(format!(
                        "parse classical rule [{line}] error: unsupported rule type: {}",
                        parsed.tp
                    ));
                    continue;
                }
                if let Err(e) = builder.add_rule(i as u32, line, data_dir, false) {
                    // 方言不支持（regexp2 独有构造等）整集回退，不静默跳过；
                    // 其余配置错误与 Go 一致 warn 跳过。
                    if e.is_unsupported() {
                        return Err(e);
                    }
                    warnings.push(format!(
                        "parse classical rule [{line}] error: {}",
                        e.message
                    ));
                }
            }
            let needs_asn = builder.needs_asn || logic_needs_asn(&builder.logic_rules);
            let mut engine = builder.finish(spec.payload.len(), targets)?;
            if needs_asn {
                engine.asn_db = Some(mmdb::AsnDb::load(data_dir)?);
            }
            Ok(ProviderMatcher::Classical(Box::new(engine)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Ip {
        parse_addr(s).unwrap()
    }

    #[test]
    fn addr_parsing() {
        assert_eq!(ip("1.2.3.4"), Ip::v4(0x01020304));
        assert!(parse_addr("010.0.0.1").is_none());
        assert!(parse_addr("1.2.3").is_none());
        assert!(parse_addr("1.2.3.4.5").is_none());
        assert!(parse_addr("256.0.0.1").is_none());
        assert!(parse_addr("1.2.3.4%eth0").is_none());
        assert_eq!(ip("::ffff:1.2.3.4").fam, 6);
        assert!(ip("::ffff:1.2.3.4").is4in6());
        assert_eq!(ip("fe80::1%eth0"), ip("fe80::1"));
        assert!(parse_addr("fe80::1%").is_none());
        assert!(parse_addr("1::2::3").is_none());
        assert_eq!(ip("0:0:0:0:0:ffff:1.2.3.4"), ip("::ffff:1.2.3.4"));
    }

    #[test]
    fn prefix_semantics() {
        let (p, b) = parse_prefix("10.1.2.3/8").unwrap(); // 不掩码
        assert!(prefix_contains(p, b, ip("10.9.9.9")));
        assert!(!prefix_contains(p, b, ip("::ffff:10.9.9.9"))); // v4 前缀不含 4in6
        let (p, b) = parse_prefix("0.0.0.0/0").unwrap();
        assert!(prefix_contains(p, b, ip("1.2.3.4")));
        assert!(!prefix_contains(p, b, ip("::ffff:1.2.3.4")));
        let (p, b) = parse_prefix("::ffff:10.0.0.0/104").unwrap();
        assert!(prefix_contains(p, b, ip("::ffff:10.9.9.9")));
        assert!(!prefix_contains(p, b, ip("10.9.9.9")));
        assert!(parse_prefix("10.0.0.0/33").is_err());
        assert!(parse_prefix("10.0.0.0/08").is_err());
        assert!(parse_prefix("10.0.0.0/-1").is_err());
        assert!(parse_prefix("::1/129").is_err());
        assert!(!prefix_contains(p, b, Ip::INVALID));
    }

    #[test]
    fn lan_semantics() {
        // 与 Go netip 实测一致：100.64/10 不是 private
        assert!(!is_lan(ip("100.64.1.1")));
        assert!(is_lan(ip("10.0.0.1")));
        assert!(is_lan(ip("172.16.0.1")));
        assert!(!is_lan(ip("172.32.0.1")));
        assert!(is_lan(ip("192.168.1.1")));
        assert!(is_lan(ip("127.5.0.1")));
        assert!(is_lan(ip("0.0.0.0")));
        assert!(is_lan(ip("224.0.0.1")));
        assert!(is_lan(ip("169.254.1.1")));
        assert!(!is_lan(ip("8.8.8.8")));
        assert!(is_lan(ip("::")));
        assert!(is_lan(ip("::1")));
        assert!(is_lan(ip("fe80::1")));
        assert!(is_lan(ip("febf::1")));
        assert!(!is_lan(ip("fec0::1")));
        assert!(is_lan(ip("ff02::1")));
        assert!(is_lan(ip("fd00::1")));
        assert!(!is_lan(ip("2001:db8::1")));
        // 4in6 按内嵌 v4 判定，但 ::ffff:0.0.0.0 不是 unspecified
        assert!(is_lan(ip("::ffff:10.0.0.1")));
        assert!(is_lan(ip("::ffff:127.0.0.1")));
        assert!(!is_lan(ip("::ffff:0.0.0.0")));
        assert!(!is_lan(ip("::ffff:100.64.0.1")));
    }

    #[test]
    fn rule_payload_parsing() {
        let p = parse_rule_payload("DOMAIN-SUFFIX, Example.COM ,T1", true);
        assert_eq!(p.tp, "DOMAIN-SUFFIX");
        assert_eq!(p.payload, "Example.COM");
        assert_eq!(p.target, "T1");

        let p = parse_rule_payload("IP-CIDR,10.0.0.0/8,T1,src,no-resolve", true);
        assert_eq!(p.payload, "10.0.0.0/8");
        assert_eq!(p.params, vec!["src", "no-resolve"]);
        assert!(params_is_src(&p.params));

        // regex payload 含逗号：target 取最后一段
        let p = parse_rule_payload("DOMAIN-REGEX,^a{1,3}\\.com$,T1", true);
        assert_eq!(p.payload, "^a{1,3}\\.com$");
        assert_eq!(p.target, "T1");

        let p = parse_rule_payload("MATCH,T9", true);
        assert_eq!(p.target, "T9");
        assert_eq!(p.payload, "");

        // 子规则 needTarget=false：params 从第 3 段起
        let p = parse_rule_payload("IP-CIDR,10.0.0.0/8,src", false);
        assert_eq!(p.params, vec!["src"]);
        let p = parse_rule_payload("DOMAIN-REGEX,^a{1,3}$", false);
        assert_eq!(p.payload, "^a{1,3}$");
    }

    #[test]
    fn port_ranges() {
        assert_eq!(parse_port_ranges("853").unwrap(), vec![(853, 853)]);
        assert_eq!(parse_port_ranges("8000-9000").unwrap(), vec![(8000, 9000)]);
        assert_eq!(
            parse_port_ranges("80/8080").unwrap(),
            vec![(80, 80), (8080, 8080)]
        );
        assert_eq!(parse_port_ranges("9000-8000").unwrap(), vec![(8000, 9000)]);
        assert!(parse_port_ranges("*").is_err());
        assert!(parse_port_ranges("").is_err());
        // Go 截断为 u16
        assert_eq!(parse_port_ranges("70000").unwrap(), vec![(4464, 4464)]);
    }

    #[test]
    fn logic_children_parsing() {
        let c = logic_children("((DOMAIN,a.com),(DST-PORT,443))").unwrap();
        assert_eq!(c, vec!["DOMAIN,a.com", "DST-PORT,443"]);
        let c = logic_children("((OR,((DOMAIN,a.com),(DOMAIN,b.com))),(NETWORK,udp))").unwrap();
        assert_eq!(c, vec!["OR,((DOMAIN,a.com),(DOMAIN,b.com))", "NETWORK,udp"]);
        let c = logic_children("(DOMAIN,a.com)").unwrap();
        assert!(c.is_empty()); // Go 语义：无子组 => 空子规则集
        assert!(logic_children("DOMAIN,a.com").is_err());
        assert!(logic_children("((DOMAIN,a.com)").is_err());
    }

    #[test]
    fn seg_index_min() {
        let idx = <SegIndex<u64>>::build(&[
            (0x0a000000, 0x0affffff, 5), // 10.0.0.0/8 下标 5
            (0x0a010000, 0x0a01ffff, 3), // 10.1.0.0/16 下标 3（更小）
            (0xc0a80000, 0xc0a8ffff, 7),
        ]);
        assert_eq!(idx.query(0x0a010203), Some(3));
        assert_eq!(idx.query(0x0a020203), Some(5));
        assert_eq!(idx.query(0xc0a80101), Some(7));
        assert_eq!(idx.query(0x08080808), None);
    }

    #[test]
    fn str_index_dedup_min() {
        let idx = StrIndex::build(vec![
            ("example.com".into(), 9),
            ("example.com".into(), 3),
            ("other.org".into(), 4),
        ]);
        assert_eq!(idx.get(b"example.com"), Some(3));
        assert_eq!(idx.get(b"other.org"), Some(4));
        assert_eq!(idx.get(b"nope.net"), None);
    }

    /// 构造最小 GeoSite.dat / GeoIP.dat 并验证 @attr AND 语义与取反。
    #[test]
    fn geo_dat_roundtrip() {
        fn varint(mut v: u64, out: &mut Vec<u8>) {
            loop {
                let b = (v & 0x7f) as u8;
                v >>= 7;
                if v == 0 {
                    out.push(b);
                    break;
                }
                out.push(b | 0x80);
            }
        }
        fn field_bytes(num: u64, payload: &[u8], out: &mut Vec<u8>) {
            varint((num << 3) | 2, out);
            varint(payload.len() as u64, out);
            out.extend_from_slice(payload);
        }
        fn domain(dtype: u64, value: &str, attrs: &[&str]) -> Vec<u8> {
            let mut d = Vec::new();
            if dtype != 0 {
                varint(1 << 3, &mut d);
                varint(dtype, &mut d);
            }
            field_bytes(2, value.as_bytes(), &mut d);
            for a in attrs {
                let mut attr = Vec::new();
                field_bytes(1, a.as_bytes(), &mut attr);
                field_bytes(3, &attr, &mut d);
            }
            d
        }
        // GeoSiteList: entry CN + entry TEST
        let mut site = Vec::new();
        for (code, domains) in [
            ("CN", vec![domain(2, "example.cn", &[])]),
            (
                "TEST",
                vec![
                    domain(2, "both.com", &["ads", "telemetry"]),
                    domain(2, "adsonly.com", &["ads"]),
                    domain(3, "full.com", &[]),
                    domain(0, "keywordx", &[]),
                    domain(1, "^rx[0-9]+\\.com$", &[]),
                ],
            ),
        ] {
            let mut entry = Vec::new();
            field_bytes(1, code.as_bytes(), &mut entry);
            for d in domains {
                field_bytes(2, &d, &mut entry);
            }
            field_bytes(1, &entry, &mut site);
        }
        // GeoIPList: entry CN 1.0.0.0/24 + 2001:db8::/32
        let mut geoip = Vec::new();
        {
            let mut entry = Vec::new();
            field_bytes(1, b"CN", &mut entry);
            {
                let (ipb, prefix) = (&[1u8, 0, 0, 0][..], 24u64);
                let mut cidr = Vec::new();
                field_bytes(1, ipb, &mut cidr);
                varint(2 << 3, &mut cidr);
                varint(prefix, &mut cidr);
                field_bytes(2, &cidr, &mut entry);
            }
            let mut v6 = [0u8; 16];
            v6[0] = 0x20;
            v6[1] = 0x01;
            v6[2] = 0x0d;
            v6[3] = 0xb8;
            let mut cidr = Vec::new();
            field_bytes(1, &v6, &mut cidr);
            varint(2 << 3, &mut cidr);
            varint(32, &mut cidr);
            field_bytes(2, &cidr, &mut entry);
            field_bytes(1, &entry, &mut geoip);
        }

        let dir = std::env::temp_dir().join(format!("rrm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("GeoSite.dat"), &site).unwrap();
        std::fs::write(dir.join("GeoIP.dat"), &geoip).unwrap();

        let m = load_geosite(&dir, "test").unwrap();
        assert!(m.matches(b"www.both.com"));
        assert!(m.matches(b"full.com"));
        assert!(!m.matches(b"www.full.com"));
        assert!(m.matches(b"xxkeywordxyy.com"));
        assert!(m.matches(b"rx42.com"));
        assert!(!m.matches(b"other.org"));

        // @ads@telemetry 是 AND：只有 both.com 保留
        let m = load_geosite(&dir, "test@ads@telemetry").unwrap();
        assert!(m.matches(b"both.com"));
        assert!(!m.matches(b"adsonly.com"));
        assert!(!m.matches(b"full.com"));

        // 取反
        let m = load_geosite(&dir, "!cn").unwrap();
        assert!(!m.matches(b"www.example.cn"));
        assert!(m.matches(b"www.other.org"));

        let g = load_geoip(&dir, "cn").unwrap();
        assert!(g.matches(ip("1.0.0.99")));
        assert!(!g.matches(ip("1.0.1.1")));
        assert!(g.matches(ip("2001:db8::1")));
        assert!(!g.matches(ip("::ffff:1.0.0.99"))); // v4 区间不含 4in6
        let g = load_geoip(&dir, "!cn").unwrap();
        assert!(!g.matches(ip("1.0.0.99")));
        assert!(g.matches(ip("8.8.8.8")));

        std::fs::remove_dir_all(&dir).ok();
    }
}
