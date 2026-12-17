//! C ABI for embedding the rule matcher in a Go (cgo) or native host.
//!
//! Contract (see `include/angelaclash_rule_match.h`):
//! - `acrm_load(config_json)` returns an opaque handle or NULL; on NULL,
//!   `acrm_last_error()` describes why. Unsupported constructs are a
//!   load error by design: the host falls back to its Go engine for
//!   the whole rule set instead of getting silently wrong answers.
//! - `acrm_match(handle, query_json, target_buf, target_cap)` returns
//!   the first-hit rule index, -1 for no match, -2 on bad input.
//!   The matched target is written NUL-terminated (truncated to fit).
//! - Handles are immutable after load and safe to query from multiple
//!   threads concurrently. `acrm_free` releases a handle; freeing NULL
//!   is a no-op. Do not free a handle while queries are in flight.

use std::cell::RefCell;
use std::ffi::{c_char, CStr};
use std::net::IpAddr;
use std::path::PathBuf;

use crate::{InType, LoadError, LoadOptions, ProviderBehavior, ProviderSpec, Query, RuleSet};

thread_local! {
    static LAST_ERROR: RefCell<std::ffi::CString> =
        RefCell::new(std::ffi::CString::new("").unwrap());
}

fn set_error(msg: &str) {
    LAST_ERROR.with(|e| {
        *e.borrow_mut() = std::ffi::CString::new(msg.replace('\0', " ")).unwrap_or_default();
    });
}

/// # Safety
/// `config_json` must be a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn acrm_load(config_json: *const c_char) -> *mut RuleSet {
    if config_json.is_null() {
        set_error("acrm_load: null config");
        return std::ptr::null_mut();
    }
    let text = match CStr::from_ptr(config_json).to_str() {
        Ok(t) => t,
        Err(_) => {
            set_error("acrm_load: config is not valid UTF-8");
            return std::ptr::null_mut();
        }
    };
    match load_from_json(text) {
        Ok(set) => Box::into_raw(Box::new(set)),
        Err(e) => {
            let kind = if e.is_unsupported() {
                "unsupported"
            } else {
                "invalid"
            };
            set_error(&format!("{kind}: {}", e.message));
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `handle` must come from `acrm_load` (or be NULL) and not be in use.
#[no_mangle]
pub unsafe extern "C" fn acrm_free(handle: *mut RuleSet) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

/// # Safety
/// `handle` must come from `acrm_load`; `query_json` a valid
/// NUL-terminated UTF-8 string; `target_buf` writable for
/// `target_cap` bytes (may be NULL when `target_cap` is 0).
#[no_mangle]
pub unsafe extern "C" fn acrm_match(
    handle: *const RuleSet,
    query_json: *const c_char,
    target_buf: *mut c_char,
    target_cap: usize,
) -> i32 {
    if handle.is_null() || query_json.is_null() {
        set_error("acrm_match: null argument");
        return -2;
    }
    let text = match CStr::from_ptr(query_json).to_str() {
        Ok(t) => t,
        Err(_) => {
            set_error("acrm_match: query is not valid UTF-8");
            return -2;
        }
    };
    let parsed = match parse_query_json(text) {
        Ok(q) => q,
        Err(e) => {
            set_error(&e.message);
            return -2;
        }
    };
    let set = &*handle;
    match set.match_query(&parsed.as_query()) {
        Some(m) => {
            if !target_buf.is_null() && target_cap > 0 {
                let bytes = m.target.as_bytes();
                let n = bytes.len().min(target_cap - 1);
                std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, target_buf, n);
                *target_buf.add(n) = 0;
            }
            m.index as i32
        }
        None => -1,
    }
}

/// # Safety
/// `handle` must come from `acrm_load` (or be NULL).
#[no_mangle]
pub unsafe extern "C" fn acrm_rule_count(handle: *const RuleSet) -> usize {
    if handle.is_null() {
        0
    } else {
        (*handle).rule_count()
    }
}

/// Last error message for this thread (never NULL, may be empty).
/// The pointer stays valid until the next acrm_* call on this thread.
#[no_mangle]
pub extern "C" fn acrm_last_error() -> *const c_char {
    LAST_ERROR.with(|e| e.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn acrm_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

// ---------------------------------------------------------------------------
// Minimal JSON reader for config/query documents (objects, arrays,
// strings with escapes, numbers, booleans, null). No external deps.
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Num(n) if *n >= 0.0 => Some(*n as u64),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn err(&self, what: &str) -> LoadError {
        LoadError::invalid(format!("json: {what} at byte {}", self.pos))
    }
    fn ws(&mut self) {
        while self.pos < self.b.len() && matches!(self.b[self.pos], b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Result<u8, LoadError> {
        self.ws();
        self.b
            .get(self.pos)
            .copied()
            .ok_or_else(|| self.err("unexpected end"))
    }
    fn value(&mut self, depth: u32) -> Result<Json, LoadError> {
        if depth > 100 {
            return Err(self.err("nesting too deep"));
        }
        match self.peek()? {
            b'{' => {
                self.pos += 1;
                let mut entries = Vec::new();
                if self.peek()? == b'}' {
                    self.pos += 1;
                    return Ok(Json::Obj(entries));
                }
                loop {
                    let key = match self.value(depth + 1)? {
                        Json::Str(s) => s,
                        _ => return Err(self.err("object key must be string")),
                    };
                    if self.peek()? != b':' {
                        return Err(self.err("expected ':'"));
                    }
                    self.pos += 1;
                    let val = self.value(depth + 1)?;
                    entries.push((key, val));
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Ok(Json::Obj(entries));
                        }
                        _ => return Err(self.err("expected ',' or '}'")),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.peek()? == b']' {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Ok(Json::Arr(items));
                        }
                        _ => return Err(self.err("expected ',' or ']'")),
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            _ => self.number(),
        }
    }
    fn literal(&mut self, word: &str, val: Json) -> Result<Json, LoadError> {
        if self.b[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(val)
        } else {
            Err(self.err("bad literal"))
        }
    }
    fn number(&mut self) -> Result<Json, LoadError> {
        let start = self.pos;
        while self.pos < self.b.len()
            && matches!(
                self.b[self.pos],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(self.err("expected value"));
        }
        let text =
            std::str::from_utf8(&self.b[start..self.pos]).map_err(|_| self.err("bad number"))?;
        text.parse::<f64>()
            .map(Json::Num)
            .map_err(|_| self.err("bad number"))
    }
    fn string(&mut self) -> Result<String, LoadError> {
        // assumes current byte is '"'
        self.pos += 1;
        let mut out = String::new();
        loop {
            let c = *self
                .b
                .get(self.pos)
                .ok_or_else(|| self.err("unterminated string"))?;
            self.pos += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = *self
                        .b
                        .get(self.pos)
                        .ok_or_else(|| self.err("unterminated escape"))?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let cp = self.hex4()?;
                            if (0xd800..0xdc00).contains(&cp) {
                                // surrogate pair
                                if self.b[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    let lo = self.hex4()?;
                                    let c = 0x10000
                                        + (((cp - 0xd800) as u32) << 10)
                                        + (lo as u32).saturating_sub(0xdc00);
                                    out.push(char::from_u32(c).unwrap_or('\u{fffd}'));
                                } else {
                                    out.push('\u{fffd}');
                                }
                            } else {
                                out.push(char::from_u32(cp as u32).unwrap_or('\u{fffd}'));
                            }
                        }
                        _ => return Err(self.err("bad escape")),
                    }
                }
                _ => {
                    // copy the full UTF-8 sequence
                    let start = self.pos - 1;
                    let len = utf8_len(c);
                    let end = (start + len).min(self.b.len());
                    match std::str::from_utf8(&self.b[start..end]) {
                        Ok(s) => {
                            out.push_str(s);
                            self.pos = end;
                        }
                        Err(_) => return Err(self.err("invalid UTF-8 in string")),
                    }
                }
            }
        }
    }
    fn hex4(&mut self) -> Result<u16, LoadError> {
        if self.pos + 4 > self.b.len() {
            return Err(self.err("bad \\u escape"));
        }
        let text = std::str::from_utf8(&self.b[self.pos..self.pos + 4])
            .map_err(|_| self.err("bad \\u escape"))?;
        self.pos += 4;
        u16::from_str_radix(text, 16).map_err(|_| self.err("bad \\u escape"))
    }
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

fn parse_json(text: &str) -> Result<Json, LoadError> {
    let mut p = Parser {
        b: text.as_bytes(),
        pos: 0,
    };
    let v = p.value(0)?;
    p.ws();
    if p.pos != p.b.len() {
        return Err(p.err("trailing characters"));
    }
    Ok(v)
}

fn str_array(v: Option<&Json>, what: &str) -> Result<Vec<String>, LoadError> {
    match v {
        None => Ok(Vec::new()),
        Some(j) => {
            let arr = j
                .as_arr()
                .ok_or_else(|| LoadError::invalid(format!("{what} must be an array")))?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(
                    item.as_str()
                        .ok_or_else(|| {
                            LoadError::invalid(format!("{what} entries must be strings"))
                        })?
                        .to_string(),
                );
            }
            Ok(out)
        }
    }
}

fn load_from_json(text: &str) -> Result<RuleSet, LoadError> {
    let root = parse_json(text)?;
    let rules = str_array(root.get("rules"), "rules")?;
    let mut opts = LoadOptions {
        data_dir: root
            .get("dataDir")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".")),
        ..Default::default()
    };
    if let Some(Json::Obj(sets)) = root.get("subRules") {
        for (name, set_rules) in sets {
            opts.sub_rules
                .push((name.clone(), str_array(Some(set_rules), "subRules")?));
        }
    }
    if let Some(Json::Obj(providers)) = root.get("providers") {
        for (name, spec) in providers {
            let behavior = match spec.get("behavior").and_then(|v| v.as_str()) {
                Some("domain") => ProviderBehavior::Domain,
                Some("ipcidr") => ProviderBehavior::IpCidr,
                Some("classical") => ProviderBehavior::Classical,
                other => {
                    return Err(LoadError::invalid(format!(
                        "provider {name:?}: unknown behavior {other:?}"
                    )))
                }
            };
            opts.providers.push((
                name.clone(),
                ProviderSpec {
                    behavior,
                    payload: str_array(spec.get("payload"), "provider payload")?,
                },
            ));
        }
    }
    RuleSet::load(&rules, &opts)
}

struct OwnedQuery {
    host: String,
    process: String,
    process_path: String,
    in_name: String,
    in_user: String,
    rematch_name: String,
    in_type: InType,
    dst_ip: Option<IpAddr>,
    src_ip: Option<IpAddr>,
    dst_port: u16,
    src_port: u16,
    in_port: u16,
    dscp: Option<u8>,
    uid: Option<u32>,
    udp: bool,
}

impl OwnedQuery {
    fn as_query(&self) -> Query<'_> {
        Query {
            host: &self.host,
            process: &self.process,
            process_path: &self.process_path,
            in_name: &self.in_name,
            in_user: &self.in_user,
            rematch_name: &self.rematch_name,
            in_type: self.in_type,
            dst_ip: self.dst_ip,
            src_ip: self.src_ip,
            dst_port: self.dst_port,
            src_port: self.src_port,
            in_port: self.in_port,
            dscp: self.dscp,
            uid: self.uid,
            udp: self.udp,
        }
    }
}

fn parse_query_json(text: &str) -> Result<OwnedQuery, LoadError> {
    let root = parse_json(text)?;
    let s = |key: &str| {
        root.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let ip = |key: &str| -> Result<Option<IpAddr>, LoadError> {
        match root.get(key).and_then(|v| v.as_str()) {
            None | Some("") => Ok(None),
            Some(text) => text
                .parse::<IpAddr>()
                .map(Some)
                .map_err(|_| LoadError::invalid(format!("query {key}: bad IP {text:?}"))),
        }
    };
    let num = |key: &str| root.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    let udp = match root.get("udp").and_then(|v| v.as_bool()) {
        Some(b) => b,
        None => root
            .get("network")
            .and_then(|v| v.as_str())
            .map(|n| n.eq_ignore_ascii_case("udp"))
            .unwrap_or(false),
    };
    let in_type = match root.get("inType").and_then(|v| v.as_str()) {
        None | Some("") => InType::Http,
        Some(name) => InType::from_name(name)
            .ok_or_else(|| LoadError::invalid(format!("query inType: unknown {name:?}")))?,
    };
    Ok(OwnedQuery {
        host: s("host"),
        process: s("process"),
        process_path: s("processPath"),
        in_name: s("inName"),
        in_user: s("inUser"),
        rematch_name: s("rematchName"),
        in_type,
        dst_ip: ip("dstIp")?,
        src_ip: ip("srcIp")?,
        dst_port: num("dstPort") as u16,
        src_port: num("srcPort") as u16,
        in_port: num("inPort") as u16,
        // Absent key = not supplied (None), not 0: DSCP,0 must not
        // match connections whose inbound never reported a DSCP.
        dscp: root.get("dscp").and_then(|v| v.as_u64()).map(|v| v as u8),
        uid: root.get("uid").and_then(|v| v.as_u64()).map(|v| v as u32),
        udp,
    })
}

/// Field-wise query for hosts that classify at line rate and cannot
/// afford JSON per query. String fields may be NULL (= empty).
/// `in_type` uses the mihomo Type order (0=HTTP, 1=HTTPS, 2=SOCKS4,
/// 3=SOCKS5, 4=SHADOWSOCKS, 5=SNELL, 6=VMESS, 7=VLESS, 8=REDIR,
/// 9=TPROXY, 10=TROJAN, 11=TUNNEL, 12=TUN, 13=TUIC, 14=HYSTERIA2,
/// 15=ANYTLS, 16=MIERU, 17=SUDOKU, 18=TRUSTTUNNEL, 19=SHADOWQUIC,
/// 20=INNER); out-of-range values are an error (-2).
#[repr(C)]
pub struct AcrmQuery {
    pub host: *const c_char,
    pub process: *const c_char,
    pub process_path: *const c_char,
    pub in_name: *const c_char,
    pub in_user: *const c_char,
    pub rematch_name: *const c_char,
    pub dst_ip: *const c_char,
    pub src_ip: *const c_char,
    pub dst_port: u16,
    pub src_port: u16,
    pub in_port: u16,
    pub dscp: u8,
    pub udp: u8,
    pub in_type: u8,
    pub uid: u32,
}

unsafe fn cstr_or_empty<'a>(p: *const c_char) -> Result<&'a str, LoadError> {
    if p.is_null() {
        Ok("")
    } else {
        CStr::from_ptr(p)
            .to_str()
            .map_err(|_| LoadError::invalid("query field is not valid UTF-8"))
    }
}

/// # Safety
/// Same contract as `acrm_match`; `query` must point to a valid
/// `AcrmQuery` whose string fields are NULL or NUL-terminated UTF-8.
#[no_mangle]
pub unsafe extern "C" fn acrm_match_fields(
    handle: *const RuleSet,
    query: *const AcrmQuery,
    target_buf: *mut c_char,
    target_cap: usize,
) -> i32 {
    if handle.is_null() || query.is_null() {
        set_error("acrm_match_fields: null argument");
        return -2;
    }
    let q = &*query;
    let parse_ip = |p: *const c_char| -> Result<Option<IpAddr>, LoadError> {
        match cstr_or_empty(p)? {
            "" => Ok(None),
            text => text
                .parse::<IpAddr>()
                .map(Some)
                .map_err(|_| LoadError::invalid(format!("query IP: bad address {text:?}"))),
        }
    };
    let built = (|| -> Result<Query<'_>, LoadError> {
        Ok(Query {
            host: cstr_or_empty(q.host)?,
            process: cstr_or_empty(q.process)?,
            process_path: cstr_or_empty(q.process_path)?,
            in_name: cstr_or_empty(q.in_name)?,
            in_user: cstr_or_empty(q.in_user)?,
            rematch_name: cstr_or_empty(q.rematch_name)?,
            in_type: InType::from_repr(q.in_type).ok_or_else(|| {
                LoadError::invalid(format!("query in_type {} out of range", q.in_type))
            })?,
            dst_ip: parse_ip(q.dst_ip)?,
            src_ip: parse_ip(q.src_ip)?,
            dst_port: q.dst_port,
            src_port: q.src_port,
            in_port: q.in_port,
            // C ABI fields are plain integers (no presence bit), so
            // they are always Some; ABI unchanged from angelaclash-core.
            dscp: Some(q.dscp),
            uid: Some(q.uid),
            udp: q.udp != 0,
        })
    })();
    let query_ref = match built {
        Ok(v) => v,
        Err(e) => {
            set_error(&e.message);
            return -2;
        }
    };
    match (*handle).match_query(&query_ref) {
        Some(m) => {
            if !target_buf.is_null() && target_cap > 0 {
                let bytes = m.target.as_bytes();
                let n = bytes.len().min(target_cap - 1);
                std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, target_buf, n);
                *target_buf.add(n) = 0;
            }
            m.index as i32
        }
        None => -1,
    }
}
