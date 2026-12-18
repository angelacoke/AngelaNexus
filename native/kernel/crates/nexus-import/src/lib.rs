//! Nexus 本地转换导入解析器：18 格式 → 统一节点模型。
//!
//! 口径正本 `docs/import-pipeline.md`：本地转换只做格式，不做分流；
//! 识别是确定性瀑布（WireGuard conf → JSON → Clash YAML → 分享链接 →
//! 客户端节点行 → base64 整包递归一层）；未知字段明示进 diagnostics，
//! 绝不静默丢；坏行进 diagnostics 不拖垮整批；全部不命中明示错误，
//! 不返回空成功。纯解析：无网络、无文件、不打日志，凭据只在返回值里。

use std::collections::BTreeMap;

use base64::Engine as _;
use serde::Serialize;
use serde_json::{json, Map, Value};

/// 输入大小上限（订阅正文防膨胀）。
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Node {
    pub name: String,
    /// 归一协议名：shadowsocks/ssr/vmess/vless/trojan/hysteria/hysteria2/
    /// tuic/anytls/socks5/http/wireguard/snell/masque。
    pub protocol: String,
    pub server: String,
    pub port: u16,
    /// mihomo 风格 proxy map（含 name/type/server/port 与协议字段），
    /// 可直接进内核配置 proxies 段。未知字段保留在 `extensions` 键下。
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Diagnostic {
    pub node: Option<String>,
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportResult {
    /// 识别到的来源格式 id（与夹具 manifest 一致）。
    pub format: String,
    pub nodes: Vec<Node>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("unsupported subscription format")]
    Unsupported,
    #[error("input too large: {0} bytes")]
    TooLarge(usize),
    #[error("empty input")]
    Empty,
    #[error("recognized format {format} but no valid nodes: {reason}")]
    NoValidNodes { format: String, reason: String },
}

/// 解析订阅正文/节点文本为统一节点模型。
pub fn parse_subscription(text: &str) -> Result<ImportResult, ImportError> {
    if text.len() > MAX_INPUT_BYTES {
        return Err(ImportError::TooLarge(text.len()));
    }
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Err(ImportError::Empty);
    }
    parse_inner(text, true)
}

fn parse_inner(text: &str, allow_base64: bool) -> Result<ImportResult, ImportError> {
    // 1. WireGuard .conf
    if text.contains("[Interface]") && text.contains("[Peer]") {
        return finish("wireguard", parse_wireguard_conf(text));
    }
    // 2. JSON（sing-box / Xray / 通用节点）
    if text.starts_with('{') || text.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(text) {
            return parse_json(&v);
        }
    }
    // 3. Clash/mihomo YAML
    if looks_like_clash_yaml(text) {
        if let Ok(r) = parse_clash_yaml(text) {
            return Ok(r);
        }
    }
    // 4/5. 分享链接与客户端节点行（可混排，逐行）
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let mut nodes = Vec::new();
    let mut diagnostics = Vec::new();
    let mut formats: Vec<&'static str> = Vec::new();
    for line in &lines {
        match parse_line(line) {
            Ok((fmt, node, mut diags)) => {
                if !formats.contains(&fmt) {
                    formats.push(fmt);
                }
                nodes.push(node);
                diagnostics.append(&mut diags);
            }
            Err(msg) => diagnostics.push(Diagnostic {
                node: None,
                field: "line".into(),
                message: msg,
            }),
        }
    }
    if !nodes.is_empty() {
        let format = if formats.len() == 1 {
            formats[0].to_string()
        } else {
            "mixed-lines".to_string()
        };
        return Ok(ImportResult {
            format,
            nodes,
            diagnostics,
        });
    }
    // 6. base64 整包（仅当不含 :// 与 " = "，递归一层）
    if allow_base64 && !text.contains("://") && !text.contains(" = ") {
        if let Some(decoded) = b64_decode_text(text) {
            if decoded.trim() != text {
                let mut r = parse_inner(decoded.trim(), false)?;
                r.format = "base64".to_string();
                return Ok(r);
            }
        }
    }
    Err(ImportError::Unsupported)
}

fn finish(
    format: &str,
    parsed: Result<(Vec<Node>, Vec<Diagnostic>), String>,
) -> Result<ImportResult, ImportError> {
    let (nodes, diagnostics) = parsed.map_err(|reason| ImportError::NoValidNodes {
        format: format.to_string(),
        reason,
    })?;
    if nodes.is_empty() {
        return Err(ImportError::NoValidNodes {
            format: format.to_string(),
            reason: "no valid nodes".into(),
        });
    }
    Ok(ImportResult {
        format: format.to_string(),
        nodes,
        diagnostics,
    })
}

/// 由节点生成完整 mihomo 风格内核配置 YAML（fail-closed：无 DIRECT，
/// MATCH 指 Proxy 组，自动优选 url-test + 手动 select）。
pub fn to_mihomo_config(
    nodes: &[Node],
    mixed_port: u16,
    controller_port: u16,
    secret: &str,
) -> String {
    let names: Vec<Value> = nodes.iter().map(|n| json!(n.name)).collect();
    let mut select_members = vec![json!("自动优选")];
    select_members.extend(names.iter().cloned());
    let config = json!({
        "mixed-port": mixed_port,
        "allow-lan": false,
        "bind-address": "127.0.0.1",
        "mode": "rule",
        "log-level": "warning",
        "ipv6": true,
        "external-controller": format!("127.0.0.1:{controller_port}"),
        "secret": secret,
        "dns": { "enable": false },
        "proxies": nodes.iter().map(|n| Value::Object(n.fields.clone())).collect::<Vec<_>>(),
        "proxy-groups": [
            {
                "name": "自动优选",
                "type": "url-test",
                "proxies": names,
                "url": "https://www.gstatic.com/generate_204",
                "interval": 300,
                "tolerance": 50,
            },
            {
                "name": "Proxy",
                "type": "select",
                "proxies": select_members,
            },
        ],
        "rules": ["MATCH,Proxy"],
    });
    serde_saphyr::to_string(&config).unwrap_or_default()
}

// ---------- 通用小工具 ----------

fn b64_decode(data: &str) -> Option<Vec<u8>> {
    let cleaned: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    let padded = {
        let rem = cleaned.len() % 4;
        if rem == 0 {
            cleaned
        } else {
            format!("{}{}", cleaned, "=".repeat(4 - rem))
        }
    };
    base64::engine::general_purpose::STANDARD
        .decode(&padded)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&padded))
        .ok()
}

fn b64_decode_text(data: &str) -> Option<String> {
    String::from_utf8(b64_decode(data)?).ok()
}

/// 百分号解码一次（不二次解码）。
fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_map(q: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(pct_decode(k), pct_decode(v));
    }
    map
}

#[allow(dead_code)]
struct UrlParts {
    scheme: String,
    userinfo: Option<String>,
    host: String,
    port: Option<u16>,
    query: BTreeMap<String, String>,
    fragment: Option<String>,
    path: String,
}

fn parse_url(line: &str) -> Result<UrlParts, String> {
    let (scheme, rest) = line
        .split_once("://")
        .ok_or_else(|| format!("not a share link: {}", truncate(line)))?;
    let (rest, fragment) = match rest.split_once('#') {
        Some((r, f)) => (r, Some(pct_decode(f))),
        None => (rest, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, query_map(q)),
        None => (rest, BTreeMap::new()),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, String::new()),
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(pct_decode(u)), h),
        None => (None, authority),
    };
    let (host, port) = parse_host_port(hostport)?;
    Ok(UrlParts {
        scheme: scheme.to_ascii_lowercase(),
        userinfo,
        host,
        port,
        query,
        fragment,
        path,
    })
}

fn parse_host_port(s: &str) -> Result<(String, Option<u16>), String> {
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("bad IPv6 host: {s}"))?;
        let port = tail
            .strip_prefix(':')
            .map(|p| p.parse::<u16>().map_err(|_| format!("bad port: {p}")))
            .transpose()?;
        return Ok((host.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => Ok((
            h.to_string(),
            Some(p.parse::<u16>().map_err(|_| format!("bad port: {p}"))?),
        )),
        _ => Ok((s.to_string(), None)),
    }
}

fn truncate(s: &str) -> String {
    s.chars().take(48).collect()
}

fn node_builder(
    name: &str,
    protocol: &str,
    mihomo_type: &str,
    server: &str,
    port: u16,
) -> (Node, Map<String, Value>) {
    let mut fields = Map::new();
    fields.insert("name".into(), json!(name));
    fields.insert("type".into(), json!(mihomo_type));
    fields.insert("server".into(), json!(server));
    fields.insert("port".into(), json!(port));
    (
        Node {
            name: name.to_string(),
            protocol: protocol.to_string(),
            server: server.to_string(),
            port,
            fields: Map::new(),
        },
        fields,
    )
}

fn set(fields: &mut Map<String, Value>, key: &str, value: Value) {
    fields.insert(key.to_string(), value);
}

fn set_opt(fields: &mut Map<String, Value>, key: &str, value: Option<&String>) {
    if let Some(v) = value.filter(|v| !v.is_empty()) {
        fields.insert(key.to_string(), json!(v));
    }
}

fn truthy(v: Option<&String>) -> bool {
    matches!(
        v.map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    )
}

// ---------- 分享链接与节点行 ----------

fn parse_line(line: &str) -> Result<(&'static str, Node, Vec<Diagnostic>), String> {
    if let Some((scheme, _)) = line.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        return match scheme.as_str() {
            "ss" => parse_ss(line).map(|n| ("shadowsocks", n, vec![])),
            "ssr" => parse_ssr(line).map(|n| ("ssr", n, vec![])),
            "vmess" => parse_vmess(line).map(|n| ("vmess", n, vec![])),
            "vless" => parse_vless_trojan(line, "vless").map(|n| ("vless", n, vec![])),
            "trojan" => parse_vless_trojan(line, "trojan").map(|n| ("trojan", n, vec![])),
            "hysteria" => parse_hysteria(line).map(|n| ("hysteria", n, vec![])),
            "hysteria2" | "hy2" => parse_hysteria2(line).map(|n| ("hysteria2", n, vec![])),
            "tuic" => parse_tuic(line).map(|n| ("tuic", n, vec![])),
            "anytls" => parse_anytls(line).map(|n| ("anytls", n, vec![])),
            "socks" | "socks5" => parse_socks_http(line, "socks5").map(|n| ("socks5", n, vec![])),
            "http" | "https" => parse_http_link(line).map(|n| ("http", n, vec![])),
            "wireguard" => parse_wireguard_link(line).map(|n| ("wireguard", n, vec![])),
            other => Err(format!("unsupported scheme: {other}")),
        };
    }
    // Quantumult X: type=host:port, k=v, ..., tag=name
    if is_quanx_line(line) {
        return parse_quanx(line).map(|n| ("quantumultx", n, vec![]));
    }
    // Surge / Loon: Name = type, host, port, ...
    if line.contains(" = ") {
        return parse_surge_loon(line);
    }
    Err(format!("unrecognized line: {}", truncate(line)))
}

fn default_name(fragment: &Option<String>, protocol: &str, host: &str) -> String {
    fragment
        .clone()
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| format!("{protocol}-{host}"))
}

fn require_port(u: &UrlParts, default: u16) -> u16 {
    u.port.unwrap_or(default)
}

fn apply_tls_query(fields: &mut Map<String, Value>, u: &UrlParts, default_tls: bool) {
    let security = u.query.get("security").map(|s| s.to_ascii_lowercase());
    let tls = default_tls
        || matches!(security.as_deref(), Some("tls" | "reality" | "xtls"))
        || truthy(u.query.get("tls"));
    if tls {
        set(fields, "tls", json!(true));
    }
    let sni = u
        .query
        .get("sni")
        .or_else(|| u.query.get("peer"))
        .or_else(|| u.query.get("servername"));
    set_opt(fields, "servername", sni);
    if truthy(u.query.get("allowInsecure"))
        || truthy(u.query.get("allow_insecure"))
        || truthy(u.query.get("insecure"))
        || truthy(u.query.get("skip-cert-verify"))
    {
        set(fields, "skip-cert-verify", json!(true));
    }
    set_opt(fields, "client-fingerprint", u.query.get("fp"));
    if let Some(alpn) = u.query.get("alpn").filter(|v| !v.is_empty()) {
        let list: Vec<Value> = alpn.split(',').map(|a| json!(a.trim())).collect();
        set(fields, "alpn", Value::Array(list));
    }
    if security.as_deref() == Some("reality") || u.query.contains_key("pbk") {
        let mut reality = Map::new();
        if let Some(pbk) = u.query.get("pbk") {
            reality.insert("public-key".into(), json!(pbk));
        }
        if let Some(sid) = u.query.get("sid") {
            reality.insert("short-id".into(), json!(sid));
        }
        if !reality.is_empty() {
            set(fields, "reality-opts", Value::Object(reality));
        }
    }
    // 传输层
    let net = u
        .query
        .get("type")
        .map_or_else(|| "tcp".into(), |s| s.to_ascii_lowercase());
    if net != "tcp" {
        set(fields, "network", json!(net));
        let opts_key = match net.as_str() {
            "ws" => Some("ws-opts"),
            "grpc" => Some("grpc-opts"),
            "h2" => Some("h2-opts"),
            "xhttp" => Some("xhttp-opts"),
            _ => None,
        };
        if let Some(key) = opts_key {
            let mut opts = Map::new();
            if net == "grpc" {
                if let Some(sn) = u.query.get("serviceName") {
                    opts.insert("grpc-service-name".into(), json!(sn));
                }
            } else {
                if let Some(p) = u.query.get("path") {
                    opts.insert("path".into(), json!(p));
                }
                if let Some(h) = u.query.get("host") {
                    opts.insert("headers".into(), json!({ "Host": h }));
                }
            }
            if !opts.is_empty() {
                set(fields, key, Value::Object(opts));
            }
        }
    }
    if truthy(u.query.get("udp")) {
        set(fields, "udp", json!(true));
    }
}

fn parse_ss(line: &str) -> Result<Node, String> {
    // ss://base64(method:password)@host:port#name 或 ss://method:password@host:port
    // 或旧式 ss://base64(method:password@host:port)#name
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, "ss", &u.host);
    let (cipher, password, host, port) =
        if u.host.is_empty() || u.port.is_none() && u.userinfo.is_none() {
            // 旧式整包 base64 在 authority 位置
            let raw = line
                .strip_prefix("ss://")
                .unwrap_or(line)
                .split('#')
                .next()
                .unwrap_or("");
            let decoded = b64_decode_text(raw).ok_or("ss: bad base64")?;
            let inner = parse_url(&format!("ss://{decoded}"))?;
            let ui = inner.userinfo.clone().ok_or("ss: missing credentials")?;
            let (c, p) = ui.split_once(':').ok_or("ss: missing cipher/password")?;
            (
                c.to_string(),
                p.to_string(),
                inner.host.clone(),
                require_port(&inner, 8388),
            )
        } else {
            let ui = u.userinfo.clone().ok_or("ss: missing credentials")?;
            let cred = if ui.contains(':') {
                ui
            } else {
                b64_decode_text(&ui).ok_or("ss: bad credential base64")?
            };
            let (c, p) = cred.split_once(':').ok_or("ss: missing cipher/password")?;
            (
                c.to_string(),
                p.to_string(),
                u.host.clone(),
                require_port(&u, 8388),
            )
        };
    let (mut node, mut fields) = node_builder(&name, "shadowsocks", "ss", &host, port);
    set(&mut fields, "cipher", json!(cipher));
    set(&mut fields, "password", json!(password));
    if let Some(plugin) = u.query.get("plugin") {
        set(&mut fields, "plugin", json!(plugin));
    }
    node.fields = fields;
    Ok(node)
}

fn parse_ssr(line: &str) -> Result<Node, String> {
    let raw = line.strip_prefix("ssr://").unwrap_or(line);
    let decoded = b64_decode_text(raw.trim()).ok_or("ssr: bad base64")?;
    let (main, query) = match decoded.split_once("/?") {
        Some((m, q)) => (m, query_map(q)),
        None => (decoded.as_str(), BTreeMap::new()),
    };
    // host:port:protocol:method:obfs:base64pass
    let parts: Vec<&str> = main.split(':').collect();
    if parts.len() < 6 {
        return Err("ssr: malformed payload".into());
    }
    let n = parts.len();
    let host = parts[..n - 5].join(":");
    let port: u16 = parts[n - 5].parse().map_err(|_| "ssr: bad port")?;
    let protocol = parts[n - 4];
    let method = parts[n - 3];
    let obfs = parts[n - 2];
    let password = b64_decode_text(parts[n - 1]).unwrap_or_else(|| parts[n - 1].to_string());
    let name = query
        .get("remarks")
        .and_then(|r| b64_decode_text(r))
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| format!("ssr-{host}"));
    let (mut node, mut fields) = node_builder(&name, "ssr", "ssr", &host, port);
    set(&mut fields, "cipher", json!(method));
    set(&mut fields, "password", json!(password));
    set(&mut fields, "protocol", json!(protocol));
    set(&mut fields, "obfs", json!(obfs));
    if let Some(v) = query.get("protoparam").and_then(|r| b64_decode_text(r)) {
        set(&mut fields, "protocol-param", json!(v));
    }
    if let Some(v) = query.get("obfsparam").and_then(|r| b64_decode_text(r)) {
        set(&mut fields, "obfs-param", json!(v));
    }
    node.fields = fields;
    Ok(node)
}

fn parse_vmess(line: &str) -> Result<Node, String> {
    let raw = line.strip_prefix("vmess://").unwrap_or(line);
    let decoded = b64_decode_text(raw.trim()).ok_or("vmess: bad base64")?;
    let v: Value = serde_json::from_str(&decoded).map_err(|e| format!("vmess: bad JSON: {e}"))?;
    let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let host = get("add");
    let port: u16 = match v.get("port") {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(443) as u16,
        _ => get("port").parse().unwrap_or(443),
    };
    let name = {
        let ps = get("ps");
        if ps.is_empty() {
            format!("vmess-{host}")
        } else {
            ps
        }
    };
    let (mut node, mut fields) = node_builder(&name, "vmess", "vmess", &host, port);
    set(&mut fields, "uuid", json!(get("id")));
    let aid: i64 = match v.get("aid") {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        _ => get("aid").parse().unwrap_or(0),
    };
    set(&mut fields, "alterId", json!(aid));
    let cipher = get("scy");
    set(
        &mut fields,
        "cipher",
        json!(if cipher.is_empty() {
            "auto".into()
        } else {
            cipher
        }),
    );
    let net = get("net");
    if !net.is_empty() && net != "tcp" {
        set(&mut fields, "network", json!(net));
        let key = match net.as_str() {
            "ws" => Some("ws-opts"),
            "grpc" => Some("grpc-opts"),
            "h2" => Some("h2-opts"),
            _ => None,
        };
        if let Some(key) = key {
            let mut opts = Map::new();
            let path = get("path");
            if !path.is_empty() {
                opts.insert("path".into(), json!(path));
            }
            let host_h = get("host");
            if !host_h.is_empty() {
                opts.insert("headers".into(), json!({ "Host": host_h }));
            }
            if !opts.is_empty() {
                set(&mut fields, key, Value::Object(opts));
            }
        }
    }
    if get("tls") == "tls" {
        set(&mut fields, "tls", json!(true));
    }
    let sni = get("sni");
    if !sni.is_empty() {
        set(&mut fields, "servername", json!(sni));
    }
    set(&mut fields, "udp", json!(true));
    node.fields = fields;
    Ok(node)
}

fn parse_vless_trojan(line: &str, protocol: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, protocol, &u.host);
    let port = require_port(&u, 443);
    let (mut node, mut fields) = node_builder(&name, protocol, protocol, &u.host, port);
    let ui = u.userinfo.clone().ok_or("missing credential")?;
    if protocol == "vless" {
        set(&mut fields, "uuid", json!(ui));
        set_opt(&mut fields, "flow", u.query.get("flow"));
        if let Some(enc) = u.query.get("encryption").filter(|e| *e != "none") {
            set(&mut fields, "encryption", json!(enc));
        }
    } else {
        set(&mut fields, "password", json!(ui));
    }
    apply_tls_query(&mut fields, &u, protocol == "trojan");
    set(&mut fields, "udp", json!(true));
    node.fields = fields;
    Ok(node)
}

fn parse_hysteria(line: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, "hysteria", &u.host);
    let port = require_port(&u, 443);
    let (mut node, mut fields) = node_builder(&name, "hysteria", "hysteria", &u.host, port);
    let auth = u
        .query
        .get("auth")
        .cloned()
        .or_else(|| u.userinfo.clone())
        .ok_or("hysteria: missing auth")?;
    set(&mut fields, "auth-str", json!(auth));
    if let Some(up) = u.query.get("upmbps").and_then(|v| v.parse::<u64>().ok()) {
        set(&mut fields, "up", json!(format!("{up} Mbps")));
    }
    if let Some(down) = u.query.get("downmbps").and_then(|v| v.parse::<u64>().ok()) {
        set(&mut fields, "down", json!(format!("{down} Mbps")));
    }
    set_opt(&mut fields, "obfs", u.query.get("obfs"));
    apply_tls_query(&mut fields, &u, true);
    node.fields = fields;
    Ok(node)
}

fn parse_hysteria2(line: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, "hysteria2", &u.host);
    let port = require_port(&u, 443);
    let (mut node, mut fields) = node_builder(&name, "hysteria2", "hysteria2", &u.host, port);
    let password = u.userinfo.clone().ok_or("hysteria2: missing password")?;
    set(&mut fields, "password", json!(password));
    set_opt(&mut fields, "obfs", u.query.get("obfs"));
    set_opt(&mut fields, "obfs-password", u.query.get("obfs-password"));
    if let Some(up) = u.query.get("up").or_else(|| u.query.get("upmbps")) {
        set(&mut fields, "up", json!(up));
    }
    if let Some(down) = u.query.get("down").or_else(|| u.query.get("downmbps")) {
        set(&mut fields, "down", json!(down));
    }
    apply_tls_query(&mut fields, &u, true);
    node.fields = fields;
    Ok(node)
}

fn parse_tuic(line: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, "tuic", &u.host);
    let port = require_port(&u, 443);
    let (mut node, mut fields) = node_builder(&name, "tuic", "tuic", &u.host, port);
    let ui = u.userinfo.clone().ok_or("tuic: missing credential")?;
    let (uuid, password) = ui.split_once(':').unwrap_or((ui.as_str(), ""));
    set(&mut fields, "uuid", json!(uuid));
    if !password.is_empty() {
        set(&mut fields, "password", json!(password));
    }
    set_opt(
        &mut fields,
        "congestion-controller",
        u.query
            .get("congestion_control")
            .or_else(|| u.query.get("congestion-controller")),
    );
    if truthy(u.query.get("reduce_rtt")) || truthy(u.query.get("reduce-rtt")) {
        set(&mut fields, "reduce-rtt", json!(true));
    }
    if truthy(u.query.get("disable_sni")) || truthy(u.query.get("disable-sni")) {
        set(&mut fields, "disable-sni", json!(true));
    }
    apply_tls_query(&mut fields, &u, true);
    node.fields = fields;
    Ok(node)
}

fn parse_anytls(line: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, "anytls", &u.host);
    let port = require_port(&u, 443);
    let (mut node, mut fields) = node_builder(&name, "anytls", "anytls", &u.host, port);
    let password = u.userinfo.clone().ok_or("anytls: missing password")?;
    set(&mut fields, "password", json!(password));
    apply_tls_query(&mut fields, &u, true);
    set(&mut fields, "udp", json!(true));
    node.fields = fields;
    Ok(node)
}

fn split_user_pass(ui: &str) -> (Option<String>, Option<String>) {
    // userinfo 可能是 base64(user:pass)
    let cred = if ui.contains(':') {
        ui.to_string()
    } else {
        b64_decode_text(ui).unwrap_or_else(|| ui.to_string())
    };
    match cred.split_once(':') {
        Some((u, p)) => (Some(u.to_string()), Some(p.to_string())),
        None if !cred.is_empty() => (Some(cred), None),
        None => (None, None),
    }
}

fn parse_socks_http(line: &str, protocol: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, protocol, &u.host);
    let port = require_port(&u, 1080);
    let (mut node, mut fields) = node_builder(&name, protocol, protocol, &u.host, port);
    if let Some(ui) = &u.userinfo {
        let (user, pass) = split_user_pass(ui);
        set_opt(&mut fields, "username", user.as_ref());
        set_opt(&mut fields, "password", pass.as_ref());
    }
    set(&mut fields, "udp", json!(true));
    node.fields = fields;
    Ok(node)
}

fn parse_http_link(line: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    // 裸 URL（无 userinfo 无 fragment）是订阅地址，不是节点——明示拒绝。
    if u.userinfo.is_none() && u.fragment.is_none() {
        return Err("bare URL looks like a subscription address, not a node link".into());
    }
    let name = default_name(&u.fragment, "http", &u.host);
    let tls = u.scheme == "https";
    let port = require_port(&u, if tls { 443 } else { 80 });
    let (mut node, mut fields) = node_builder(&name, "http", "http", &u.host, port);
    if let Some(ui) = &u.userinfo {
        let (user, pass) = split_user_pass(ui);
        set_opt(&mut fields, "username", user.as_ref());
        set_opt(&mut fields, "password", pass.as_ref());
    }
    if tls {
        set(&mut fields, "tls", json!(true));
    }
    set_opt(&mut fields, "sni", u.query.get("sni"));
    node.fields = fields;
    Ok(node)
}

fn parse_wireguard_link(line: &str) -> Result<Node, String> {
    let u = parse_url(line)?;
    let name = default_name(&u.fragment, "wireguard", &u.host);
    let port = require_port(&u, 51820);
    let (mut node, mut fields) = node_builder(&name, "wireguard", "wireguard", &u.host, port);
    if let Some(pk) = &u.userinfo {
        set(&mut fields, "private-key", json!(pk));
    }
    set_opt(&mut fields, "public-key", u.query.get("publickey"));
    set_opt(&mut fields, "pre-shared-key", u.query.get("presharedkey"));
    set_opt(&mut fields, "ip", u.query.get("address"));
    if let Some(mtu) = u.query.get("mtu").and_then(|v| v.parse::<u64>().ok()) {
        set(&mut fields, "mtu", json!(mtu));
    }
    set(&mut fields, "udp", json!(true));
    node.fields = fields;
    Ok(node)
}

// ---------- WireGuard .conf ----------

fn parse_wireguard_conf(text: &str) -> Result<(Vec<Node>, Vec<Diagnostic>), String> {
    let mut section = "";
    let mut iface: BTreeMap<String, String> = BTreeMap::new();
    let mut peer: BTreeMap<String, String> = BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            section = if line.eq_ignore_ascii_case("[Interface]") {
                "interface"
            } else if line.eq_ignore_ascii_case("[Peer]") {
                "peer"
            } else {
                ""
            };
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let map = match section {
                "interface" => &mut iface,
                "peer" => &mut peer,
                _ => continue,
            };
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let endpoint = peer.get("endpoint").ok_or("wireguard: missing Endpoint")?;
    let (host, port) = parse_host_port(endpoint)?;
    let port = port.ok_or("wireguard: endpoint missing port")?;
    let name = format!("wireguard-{host}");
    let (mut node, mut fields) = node_builder(&name, "wireguard", "wireguard", &host, port);
    set_opt(&mut fields, "private-key", iface.get("privatekey"));
    set_opt(&mut fields, "public-key", peer.get("publickey"));
    set_opt(&mut fields, "pre-shared-key", peer.get("presharedkey"));
    if let Some(addr) = iface.get("address") {
        for part in addr.split(',').map(str::trim) {
            if part.contains(':') {
                set(&mut fields, "ipv6", json!(part));
            } else {
                set(&mut fields, "ip", json!(part));
            }
        }
    }
    if let Some(mtu) = iface.get("mtu").and_then(|v| v.parse::<u64>().ok()) {
        set(&mut fields, "mtu", json!(mtu));
    }
    if let Some(keepalive) = peer
        .get("persistentkeepalive")
        .and_then(|v| v.parse::<u64>().ok())
    {
        set(&mut fields, "persistent-keepalive", json!(keepalive));
    }
    set(&mut fields, "udp", json!(true));
    node.fields = fields;
    Ok((vec![node], vec![]))
}

// ---------- JSON：sing-box / Xray / 通用 ----------

fn parse_json(v: &Value) -> Result<ImportResult, ImportError> {
    if let Some(outbounds) = v.get("outbounds").and_then(Value::as_array) {
        let is_xray = v.get("routing").is_some()
            || outbounds
                .iter()
                .any(|o| o.get("protocol").is_some() && o.get("settings").is_some());
        if is_xray {
            return finish("xray", Ok(parse_xray_outbounds(outbounds)));
        }
        return finish("sing-box", Ok(parse_singbox_outbounds(outbounds)));
    }
    // 单节点 JSON / 节点数组
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        _ => vec![v],
    };
    let mut nodes = Vec::new();
    let mut diagnostics = Vec::new();
    for item in items {
        match clash_node_from_map(item, &mut diagnostics) {
            Ok(n) => nodes.push(n),
            Err(e) => diagnostics.push(Diagnostic {
                node: None,
                field: "json".into(),
                message: e,
            }),
        }
    }
    finish("json", Ok((nodes, diagnostics)))
}

const NON_NODE_TYPES: &[&str] = &[
    "direct",
    "block",
    "dns",
    "selector",
    "urltest",
    "freedom",
    "blackhole",
    "loopback",
];

fn canonical_protocol(t: &str) -> String {
    match t.to_ascii_lowercase().as_str() {
        "ss" | "shadowsocks" => "shadowsocks".into(),
        "hy2" => "hysteria2".into(),
        "socks" => "socks5".into(),
        other => other.to_string(),
    }
}

fn mihomo_type(protocol: &str) -> &str {
    match protocol {
        "shadowsocks" => "ss",
        other => other,
    }
}

fn parse_singbox_outbounds(outbounds: &[Value]) -> (Vec<Node>, Vec<Diagnostic>) {
    let mut nodes = Vec::new();
    let mut diagnostics = Vec::new();
    for ob in outbounds {
        let ty = ob.get("type").and_then(Value::as_str).unwrap_or("");
        if NON_NODE_TYPES.contains(&ty) {
            continue;
        }
        let protocol = canonical_protocol(ty);
        let name = ob
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or(&protocol)
            .to_string();
        let server = ob
            .get("server")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let port = ob.get("server_port").and_then(Value::as_u64).unwrap_or(443) as u16;
        if server.is_empty() {
            diagnostics.push(Diagnostic {
                node: Some(name),
                field: "server".into(),
                message: "missing server, node skipped".into(),
            });
            continue;
        }
        let (mut node, mut fields) =
            node_builder(&name, &protocol, mihomo_type(&protocol), &server, port);
        for (src, dst) in [
            ("uuid", "uuid"),
            ("password", "password"),
            ("flow", "flow"),
            ("method", "cipher"),
            ("username", "username"),
            ("private_key", "private-key"),
            ("peer_public_key", "public-key"),
            ("pre_shared_key", "pre-shared-key"),
            ("congestion_control", "congestion-controller"),
        ] {
            if let Some(val) = ob.get(src) {
                fields.insert(dst.into(), val.clone());
            }
        }
        if let Some(obfs) = ob.get("obfs") {
            if let Some(t) = obfs.get("type") {
                fields.insert("obfs".into(), t.clone());
            }
            if let Some(p) = obfs.get("password") {
                fields.insert("obfs-password".into(), p.clone());
            }
        }
        if let Some(tls) = ob.get("tls") {
            if tls.get("enabled").and_then(Value::as_bool) == Some(true) {
                set(&mut fields, "tls", json!(true));
            }
            if let Some(sn) = tls.get("server_name") {
                fields.insert("servername".into(), sn.clone());
            }
            if tls.get("insecure").and_then(Value::as_bool) == Some(true) {
                set(&mut fields, "skip-cert-verify", json!(true));
            }
            if let Some(alpn) = tls.get("alpn") {
                fields.insert("alpn".into(), alpn.clone());
            }
            if let Some(fp) = tls.get("utls").and_then(|u| u.get("fingerprint")) {
                fields.insert("client-fingerprint".into(), fp.clone());
            }
            if let Some(reality) = tls.get("reality") {
                let mut r = Map::new();
                if let Some(pk) = reality.get("public_key") {
                    r.insert("public-key".into(), pk.clone());
                }
                if let Some(sid) = reality.get("short_id") {
                    r.insert("short-id".into(), sid.clone());
                }
                if !r.is_empty() {
                    set(&mut fields, "reality-opts", Value::Object(r));
                }
            }
        }
        if let Some(transport) = ob.get("transport") {
            if let Some(t) = transport.get("type").and_then(Value::as_str) {
                if t != "tcp" {
                    set(&mut fields, "network", json!(t));
                }
            }
        }
        node.fields = fields;
        nodes.push(node);
    }
    (nodes, diagnostics)
}

fn parse_xray_outbounds(outbounds: &[Value]) -> (Vec<Node>, Vec<Diagnostic>) {
    let mut nodes = Vec::new();
    let mut diagnostics = Vec::new();
    for ob in outbounds {
        let proto_raw = ob.get("protocol").and_then(Value::as_str).unwrap_or("");
        if NON_NODE_TYPES.contains(&proto_raw) {
            continue;
        }
        let protocol = canonical_protocol(proto_raw);
        let name = ob
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or(&protocol)
            .to_string();
        let settings = ob.get("settings").cloned().unwrap_or_else(|| json!({}));
        // vnext[0]（vmess/vless）或 servers[0]（trojan/ss/socks/http）
        let endpoint = settings
            .get("vnext")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .or_else(|| {
                settings
                    .get("servers")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
            });
        let Some(endpoint) = endpoint else {
            diagnostics.push(Diagnostic {
                node: Some(name),
                field: "settings".into(),
                message: "no vnext/servers endpoint, node skipped".into(),
            });
            continue;
        };
        let server = endpoint
            .get("address")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let port = endpoint.get("port").and_then(Value::as_u64).unwrap_or(443) as u16;
        let (mut node, mut fields) =
            node_builder(&name, &protocol, mihomo_type(&protocol), &server, port);
        if let Some(user) = endpoint
            .get("users")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            if let Some(id) = user.get("id") {
                fields.insert("uuid".into(), id.clone());
            }
            if let Some(flow) = user.get("flow") {
                fields.insert("flow".into(), flow.clone());
            }
            if let Some(sec) = user.get("security") {
                fields.insert("cipher".into(), sec.clone());
            }
            if let Some(aid) = user.get("alterId") {
                fields.insert("alterId".into(), aid.clone());
            }
        }
        for (src, dst) in [
            ("password", "password"),
            ("method", "cipher"),
            ("user", "username"),
            ("pass", "password"),
        ] {
            if let Some(val) = endpoint.get(src) {
                fields.insert(dst.into(), val.clone());
            }
        }
        if let Some(stream) = ob.get("streamSettings") {
            let network = stream
                .get("network")
                .and_then(Value::as_str)
                .unwrap_or("tcp");
            if network != "tcp" {
                set(&mut fields, "network", json!(network));
            }
            let security = stream.get("security").and_then(Value::as_str).unwrap_or("");
            if security == "tls" || security == "reality" {
                set(&mut fields, "tls", json!(true));
            }
            let tls_settings = stream
                .get("tlsSettings")
                .or_else(|| stream.get("realitySettings"));
            if let Some(ts) = tls_settings {
                if let Some(sn) = ts.get("serverName") {
                    fields.insert("servername".into(), sn.clone());
                }
                if let Some(fp) = ts.get("fingerprint") {
                    fields.insert("client-fingerprint".into(), fp.clone());
                }
                if ts.get("allowInsecure").and_then(Value::as_bool) == Some(true) {
                    set(&mut fields, "skip-cert-verify", json!(true));
                }
                let mut reality = Map::new();
                if let Some(pk) = ts.get("publicKey") {
                    reality.insert("public-key".into(), pk.clone());
                }
                if let Some(sid) = ts.get("shortId") {
                    reality.insert("short-id".into(), sid.clone());
                }
                if !reality.is_empty() {
                    set(&mut fields, "reality-opts", Value::Object(reality));
                }
            }
            if network == "ws" {
                if let Some(ws) = stream.get("wsSettings") {
                    let mut opts = Map::new();
                    if let Some(p) = ws.get("path") {
                        opts.insert("path".into(), p.clone());
                    }
                    if let Some(h) = ws.get("headers") {
                        opts.insert("headers".into(), h.clone());
                    }
                    if !opts.is_empty() {
                        set(&mut fields, "ws-opts", Value::Object(opts));
                    }
                }
            }
            if network == "grpc" {
                if let Some(sn) = stream
                    .get("grpcSettings")
                    .and_then(|g| g.get("serviceName"))
                {
                    set(&mut fields, "grpc-opts", json!({ "grpc-service-name": sn }));
                }
            }
        }
        node.fields = fields;
        nodes.push(node);
    }
    (nodes, diagnostics)
}

// ---------- Clash/mihomo YAML ----------

fn looks_like_clash_yaml(text: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("proxies:") || t.starts_with("- name:") || t.starts_with("name:")
    }) && (text.contains("type:") && text.contains("server:"))
}

/// 已知 mihomo proxy 字段集；之外的键进 extensions 并报 diagnostics。
const KNOWN_PROXY_FIELDS: &[&str] = &[
    "name",
    "type",
    "server",
    "port",
    "uuid",
    "password",
    "username",
    "cipher",
    "alterId",
    "flow",
    "tls",
    "servername",
    "sni",
    "skip-cert-verify",
    "udp",
    "network",
    "ws-opts",
    "grpc-opts",
    "h2-opts",
    "xhttp-opts",
    "reality-opts",
    "client-fingerprint",
    "fingerprint",
    "alpn",
    "obfs",
    "obfs-password",
    "obfs-param",
    "protocol",
    "protocol-param",
    "auth-str",
    "up",
    "down",
    "congestion-controller",
    "reduce-rtt",
    "disable-sni",
    "private-key",
    "public-key",
    "pre-shared-key",
    "ip",
    "ipv6",
    "mtu",
    "persistent-keepalive",
    "plugin",
    "plugin-opts",
    "dialer-proxy",
    "encryption",
    "packet-encoding",
    "global-padding",
    "authenticated-length",
    "psk",
    "version",
    "ports",
    "hop-interval",
    "recv-window",
    "recv-window-conn",
    "disable-mtu-discovery",
    "ech-opts",
    "smux",
    "tfo",
    "mptcp",
    "interface-name",
    "routing-mark",
    "ip-version",
    "udp-over-tcp",
    "udp-over-tcp-version",
    "headers",
    "path",
    "host",
    "key",
    "cert",
    "private-key-passphrase",
    "reserved",
    "allowed-ips",
    "dns",
    "remote-dns-resolve",
    "amnezia-wg-option",
    "auth",
    "auth-param",
    "obfs-host",
    "obfs-uri",
    "skip-cert-verify",
    "sni",
    "peer",
];

fn clash_node_from_map(item: &Value, diagnostics: &mut Vec<Diagnostic>) -> Result<Node, String> {
    let obj = item.as_object().ok_or("node is not a map")?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or("node missing name")?
        .to_string();
    let ty = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or("node missing type")?;
    let protocol = canonical_protocol(ty);
    let server = obj
        .get("server")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let port = obj.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
    if server.is_empty() || port == 0 {
        return Err(format!("node {name} missing server/port"));
    }
    let (mut node, mut fields) =
        node_builder(&name, &protocol, mihomo_type(&protocol), &server, port);
    let mut extensions = Map::new();
    for (k, v) in obj {
        if ["name", "type", "server", "port"].contains(&k.as_str()) {
            continue;
        }
        if k.starts_with("__") || k == "constructor" {
            diagnostics.push(Diagnostic {
                node: Some(name.clone()),
                field: k.clone(),
                message: "protected key dropped".into(),
            });
            continue;
        }
        if KNOWN_PROXY_FIELDS.contains(&k.as_str()) {
            fields.insert(k.clone(), v.clone());
        } else {
            extensions.insert(k.clone(), v.clone());
            diagnostics.push(Diagnostic {
                node: Some(name.clone()),
                field: k.clone(),
                message: "unknown field preserved in extensions".into(),
            });
        }
    }
    if !extensions.is_empty() {
        fields.insert("extensions".into(), Value::Object(extensions));
    }
    node.fields = fields;
    Ok(node)
}

fn parse_clash_yaml(text: &str) -> Result<ImportResult, ImportError> {
    let v: Value = serde_saphyr::from_str(text).map_err(|_| ImportError::Unsupported)?;
    let mut diagnostics = Vec::new();
    let mut nodes = Vec::new();
    let items: Vec<&Value> = if let Some(proxies) = v.get("proxies").and_then(Value::as_array) {
        proxies.iter().collect()
    } else if let Value::Array(a) = &v {
        a.iter().collect()
    } else if v.get("name").is_some() && v.get("type").is_some() {
        vec![&v]
    } else {
        return Err(ImportError::Unsupported);
    };
    for item in items {
        match clash_node_from_map(item, &mut diagnostics) {
            Ok(n) => nodes.push(n),
            Err(e) => diagnostics.push(Diagnostic {
                node: None,
                field: "proxies".into(),
                message: e,
            }),
        }
    }
    finish("clashyaml", Ok((nodes, diagnostics)))
}

// ---------- Quantumult X 节点行 ----------

fn is_quanx_line(line: &str) -> bool {
    let Some((head, _)) = line.split_once('=') else {
        return false;
    };
    let ty = head.trim().to_ascii_lowercase();
    matches!(
        ty.as_str(),
        "shadowsocks"
            | "ss"
            | "vmess"
            | "vless"
            | "trojan"
            | "http"
            | "https"
            | "socks5"
            | "hysteria2"
            | "tuic"
            | "anytls"
            | "snell"
    ) && line.contains("tag=")
        && !line.contains(" = ")
}

fn split_kv_pairs(s: &str) -> Vec<(String, String)> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .filter_map(|p| {
            p.split_once('=')
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect()
}

fn parse_quanx(line: &str) -> Result<Node, String> {
    let (head, rest) = line.split_once('=').ok_or("quanx: malformed")?;
    let ty = head.trim().to_ascii_lowercase();
    let protocol = canonical_protocol(&ty);
    // rest 首段 host:port，其余 k=v
    let mut segments = rest.splitn(2, ',');
    let hostport = segments.next().unwrap_or("").trim();
    let (host, port) = parse_host_port(hostport)?;
    let port = port.ok_or("quanx: missing port")?;
    let kv: BTreeMap<String, String> = segments
        .next()
        .map(split_kv_pairs)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let name = kv
        .get("tag")
        .cloned()
        .unwrap_or_else(|| format!("{protocol}-{host}"));
    let (mut node, mut fields) =
        node_builder(&name, &protocol, mihomo_type(&protocol), &host, port);
    match protocol.as_str() {
        "vmess" | "vless" => {
            // QuanX vmess 的 uuid 在 password= 字段（源语义映射）
            if let Some(uuid) = kv.get("password") {
                set(&mut fields, "uuid", json!(uuid));
            }
            let method = kv.get("method").cloned().unwrap_or_else(|| "auto".into());
            set(&mut fields, "cipher", json!(method));
        }
        "shadowsocks" => {
            set_opt(&mut fields, "cipher", kv.get("method"));
            set_opt(&mut fields, "password", kv.get("password"));
        }
        "snell" => {
            set_opt(&mut fields, "psk", kv.get("password"));
            if let Some(v) = kv.get("version").and_then(|v| v.parse::<u64>().ok()) {
                set(&mut fields, "version", json!(v));
            }
        }
        _ => {
            set_opt(&mut fields, "password", kv.get("password"));
            set_opt(&mut fields, "username", kv.get("username"));
        }
    }
    // obfs=wss/ws/http：传输层；wss 含 tls
    if let Some(obfs) = kv.get("obfs").map(|s| s.to_ascii_lowercase()) {
        match obfs.as_str() {
            "wss" => {
                set(&mut fields, "network", json!("ws"));
                set(&mut fields, "tls", json!(true));
            }
            "ws" => set(&mut fields, "network", json!("ws")),
            "over-tls" => set(&mut fields, "tls", json!(true)),
            _ => {}
        }
        if fields.get("network").and_then(Value::as_str) == Some("ws") {
            let mut opts = Map::new();
            if let Some(uri) = kv.get("obfs-uri") {
                opts.insert("path".into(), json!(uri));
            }
            if let Some(h) = kv.get("obfs-host") {
                opts.insert("headers".into(), json!({ "Host": h }));
            }
            if !opts.is_empty() {
                set(&mut fields, "ws-opts", Value::Object(opts));
            }
        }
    }
    if kv.get("tls-verification").map(|v| v == "false") == Some(true) {
        set(&mut fields, "skip-cert-verify", json!(true));
    }
    if truthy(kv.get("udp-relay")) {
        set(&mut fields, "udp", json!(true));
    }
    node.fields = fields;
    Ok(node)
}

// ---------- Surge / Loon 节点行 ----------

fn parse_surge_loon(line: &str) -> Result<(&'static str, Node, Vec<Diagnostic>), String> {
    let (name, rest) = line.split_once(" = ").ok_or("surge/loon: malformed")?;
    let name = name.trim().to_string();
    let mut parts = rest.split(',').map(str::trim);
    let ty = parts
        .next()
        .ok_or("surge/loon: missing type")?
        .to_ascii_lowercase();
    let protocol = canonical_protocol(&ty);
    let host = parts.next().ok_or("surge/loon: missing host")?.to_string();
    let port: u16 = parts
        .next()
        .ok_or("surge/loon: missing port")?
        .parse()
        .map_err(|_| "surge/loon: bad port")?;
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    let mut positional: Vec<String> = Vec::new();
    for part in parts.filter(|p| !p.is_empty()) {
        match part.split_once('=') {
            Some((k, v)) => {
                kv.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
            None => positional.push(part.to_string()),
        }
    }
    // 格式标签由特征键判定，判定不了标 surge-loon-line，不硬猜
    let format: &'static str =
        if kv.contains_key("tls-name") || kv.contains_key("congestion-controller") {
            "loon"
        } else if kv.contains_key("encrypt-method") {
            "surge"
        } else {
            "surge-loon-line"
        };
    let (mut node, mut fields) =
        node_builder(&name, &protocol, mihomo_type(&protocol), &host, port);
    match protocol.as_str() {
        "shadowsocks" => {
            set_opt(
                &mut fields,
                "cipher",
                kv.get("encrypt-method").or_else(|| kv.get("method")),
            );
            set_opt(&mut fields, "password", kv.get("password"));
        }
        "vmess" | "vless" => {
            set_opt(
                &mut fields,
                "uuid",
                kv.get("username").or_else(|| kv.get("uuid")),
            );
            set_opt(&mut fields, "cipher", kv.get("encrypt-method"));
        }
        "tuic" => {
            // Loon tuic 的 uuid 在 username= 字段
            set_opt(&mut fields, "uuid", kv.get("username"));
            set_opt(&mut fields, "password", kv.get("password"));
            set_opt(
                &mut fields,
                "congestion-controller",
                kv.get("congestion-controller"),
            );
        }
        "snell" => {
            set_opt(&mut fields, "psk", kv.get("psk"));
            if let Some(v) = kv.get("version").and_then(|v| v.parse::<u64>().ok()) {
                set(&mut fields, "version", json!(v));
            }
        }
        _ => {
            set_opt(&mut fields, "password", kv.get("password"));
            set_opt(&mut fields, "username", kv.get("username"));
        }
    }
    if positional.iter().any(|p| p.eq_ignore_ascii_case("tls")) || truthy(kv.get("tls")) {
        set(&mut fields, "tls", json!(true));
    }
    if matches!(
        protocol.as_str(),
        "trojan" | "hysteria2" | "tuic" | "anytls"
    ) {
        set(&mut fields, "tls", json!(true));
    }
    let sni = kv
        .get("sni")
        .or_else(|| kv.get("tls-name"))
        .or_else(|| kv.get("peer"));
    set_opt(&mut fields, "servername", sni);
    if truthy(kv.get("skip-cert-verify")) {
        set(&mut fields, "skip-cert-verify", json!(true));
    }
    if let Some(alpn) = kv.get("alpn").filter(|v| !v.is_empty()) {
        let list: Vec<Value> = alpn.split(';').map(|a| json!(a.trim())).collect();
        set(&mut fields, "alpn", Value::Array(list));
    }
    if truthy(kv.get("udp-relay")) || truthy(kv.get("udp")) {
        set(&mut fields, "udp", json!(true));
    }
    if let Some(ws) = kv.get("ws").filter(|v| truthy(Some(v))) {
        let _ = ws;
        set(&mut fields, "network", json!("ws"));
        let mut opts = Map::new();
        if let Some(p) = kv.get("ws-path") {
            opts.insert("path".into(), json!(p));
        }
        if let Some(h) = kv.get("ws-headers") {
            opts.insert("headers".into(), json!({ "Host": h }));
        }
        if !opts.is_empty() {
            set(&mut fields, "ws-opts", Value::Object(opts));
        }
    }
    node.fields = fields;
    Ok((format, node, vec![]))
}
