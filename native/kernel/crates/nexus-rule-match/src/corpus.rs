//! Golden-corpus JSON parsing (hand-written, arena based; avoids
//! per-string allocation). Used by the differential tests, the bench
//! binary and the FFI config loader. Not a general JSON parser: it
//! understands the corpus/config shapes this crate defines.

use crate::{
    err, lower_into, parse_addr, InType, Ip, LoadError, LoadOptions, ProviderBehavior,
    ProviderSpec, Query, Res,
};

pub struct CorpusQuery {
    pub host_off: u32,
    pub host_len: u32,
    pub proc_off: u32,
    pub proc_len: u32,
    pub path_off: u32,
    pub path_len: u32,
    /// in_name / in_user / rematch_name 原样存 arena（大小写敏感，不小写）
    pub in_name_off: u32,
    pub in_name_len: u32,
    pub in_user_off: u32,
    pub in_user_len: u32,
    pub rematch_off: u32,
    pub rematch_len: u32,
    pub dst: Ip,
    pub src: Ip,
    pub dst_port: u16,
    pub src_port: u16,
    pub in_port: u16,
    pub dscp: u8,
    pub uid: u32,
    pub in_type: InType,
    pub udp: bool,
}

pub struct Corpus {
    /// 规则原文 arena + 每条 (off) 偏移（末尾哨兵），check 明细用。
    pub rule_text: Vec<u8>,
    pub rule_offs: Vec<u32>,
    /// 查询 host（已小写）/ process / processPath（已小写）共用 arena。
    pub str_arena: Vec<u8>,
    pub queries: Vec<CorpusQuery>,
    pub expected: Vec<i32>,
    /// 与 expected 平行：首命中 target（SUB-RULE 为内层 adapter），
    /// 无命中为空串。旧语料无此字段时为空 Vec。
    pub expected_targets: Vec<String>,
    pub sub_rules: Vec<(String, Vec<String>)>,
    /// (name, behavior, payload)
    pub providers: Vec<(String, String, Vec<String>)>,
}

impl Corpus {
    pub fn rule_str(&self, i: usize) -> &str {
        let s = self.rule_offs[i] as usize;
        let e = self.rule_offs[i + 1] as usize;
        std::str::from_utf8(&self.rule_text[s..e]).unwrap_or("<invalid utf8>")
    }
    pub fn arena_str(&self, off: u32, len: u32) -> &[u8] {
        &self.str_arena[off as usize..(off + len) as usize]
    }
    pub fn rules(&self) -> Vec<String> {
        (0..self.rule_offs.len() - 1)
            .map(|i| self.rule_str(i).to_string())
            .collect()
    }
    pub fn load_options(&self, data_dir: std::path::PathBuf) -> LoadOptions {
        LoadOptions {
            data_dir,
            sub_rules: self.sub_rules.clone(),
            providers: self
                .providers
                .iter()
                .map(|(name, behavior, payload)| {
                    (
                        name.clone(),
                        ProviderSpec {
                            behavior: match behavior.as_str() {
                                "ipcidr" => ProviderBehavior::IpCidr,
                                "classical" => ProviderBehavior::Classical,
                                _ => ProviderBehavior::Domain,
                            },
                            payload: payload.clone(),
                        },
                    )
                })
                .collect(),
        }
    }
}

impl CorpusQuery {
    pub fn to_query<'a>(&self, corpus: &'a Corpus) -> Query<'a> {
        let text =
            |off: u32, len: u32| std::str::from_utf8(corpus.arena_str(off, len)).unwrap_or("");
        Query {
            host: text(self.host_off, self.host_len),
            process: text(self.proc_off, self.proc_len),
            process_path: text(self.path_off, self.path_len),
            in_name: text(self.in_name_off, self.in_name_len),
            in_user: text(self.in_user_off, self.in_user_len),
            rematch_name: text(self.rematch_off, self.rematch_len),
            in_type: self.in_type,
            dst_ip: self.dst.to_ip_addr(),
            src_ip: self.src.to_ip_addr(),
            dst_port: self.dst_port,
            src_port: self.src_port,
            in_port: self.in_port,
            // Corpus queries carry explicit values (golden harness
            // semantics); absent keys defaulted to 0 there, so Some(0)
            // is the faithful wrap.
            dscp: Some(self.dscp),
            uid: Some(self.uid),
            udp: self.udp,
        }
    }
}

struct Json<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Json<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Res<u8> {
        self.ws();
        self.b
            .get(self.i)
            .copied()
            .ok_or_else(|| LoadError::invalid("unexpected EOF in JSON"))
    }
    fn expect(&mut self, c: u8) -> Res<()> {
        if self.peek()? == c {
            self.i += 1;
            Ok(())
        } else {
            err(format!("JSON: expected {:?} at {}", c as char, self.i))
        }
    }
    fn eat(&mut self, c: u8) -> Res<bool> {
        if self.peek()? == c {
            self.i += 1;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    /// 解析 JSON 字符串，解码后追加到 out，返回 (off, len)。
    fn string_into(&mut self, out: &mut Vec<u8>) -> Res<(u32, u32)> {
        self.expect(b'"')?;
        let off = out.len() as u32;
        loop {
            if self.i >= self.b.len() {
                return err("JSON: unterminated string");
            }
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    if self.i >= self.b.len() {
                        return err("JSON: bad escape");
                    }
                    let e = self.b[self.i];
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let cp = self.hex4()?;
                            let ch = if (0xd800..0xdc00).contains(&cp) {
                                // 高代理，期望 \uXXXX 低代理
                                if self.i + 1 < self.b.len()
                                    && self.b[self.i] == b'\\'
                                    && self.b[self.i + 1] == b'u'
                                {
                                    self.i += 2;
                                    let lo = self.hex4()?;
                                    if (0xdc00..0xe000).contains(&lo) {
                                        char::from_u32(
                                            0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00),
                                        )
                                        .unwrap_or('\u{fffd}')
                                    } else {
                                        '\u{fffd}'
                                    }
                                } else {
                                    '\u{fffd}'
                                }
                            } else {
                                char::from_u32(cp).unwrap_or('\u{fffd}')
                            };
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return err("JSON: bad escape"),
                    }
                }
                _ => out.push(c),
            }
        }
        Ok((off, out.len() as u32 - off))
    }
    fn hex4(&mut self) -> Res<u32> {
        if self.i + 4 > self.b.len() {
            return err("JSON: bad \\u escape");
        }
        let s = std::str::from_utf8(&self.b[self.i..self.i + 4])
            .map_err(|_| LoadError::invalid("JSON: bad \\u"))?;
        self.i += 4;
        u32::from_str_radix(s, 16).map_err(|_| LoadError::invalid("JSON: bad \\u"))
    }
    fn string(&mut self) -> Res<String> {
        let mut v = Vec::new();
        self.string_into(&mut v)?;
        String::from_utf8(v).map_err(|_| LoadError::invalid("JSON: string not utf8"))
    }
    fn number_i64(&mut self) -> Res<i64> {
        self.ws();
        let start = self.i;
        if self.i < self.b.len() && self.b[self.i] == b'-' {
            self.i += 1;
        }
        while self.i < self.b.len()
            && matches!(
                self.b[self.i],
                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
            )
        {
            self.i += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.i])
            .map_err(|_| LoadError::invalid("JSON: bad number"))?;
        // 语料里是整数；浮点写法截断兼容
        if let Ok(v) = s.parse::<i64>() {
            Ok(v)
        } else {
            s.parse::<f64>()
                .map(|v| v as i64)
                .map_err(|_| LoadError::invalid("JSON: bad number"))
        }
    }
    fn skip_value(&mut self) -> Res<()> {
        match self.peek()? {
            b'"' => {
                let mut sink = Vec::new();
                self.string_into(&mut sink)?;
            }
            b'{' => {
                self.i += 1;
                if self.eat(b'}')? {
                    return Ok(());
                }
                loop {
                    self.string()?;
                    self.expect(b':')?;
                    self.skip_value()?;
                    if self.eat(b'}')? {
                        break;
                    }
                    self.expect(b',')?;
                }
            }
            b'[' => {
                self.i += 1;
                if self.eat(b']')? {
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    if self.eat(b']')? {
                        break;
                    }
                    self.expect(b',')?;
                }
            }
            _ => {
                // true/false/null/number
                while self.i < self.b.len()
                    && !matches!(
                        self.b[self.i],
                        b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
                    )
                {
                    self.i += 1;
                }
            }
        }
        Ok(())
    }
}

pub fn parse_corpus(bytes: &[u8]) -> Res<Corpus> {
    let mut j = Json { b: bytes, i: 0 };
    let mut corpus = Corpus {
        rule_text: Vec::new(),
        rule_offs: vec![0],
        str_arena: Vec::new(),
        queries: Vec::new(),
        expected: Vec::new(),
        expected_targets: Vec::new(),
        sub_rules: Vec::new(),
        providers: Vec::new(),
    };
    j.expect(b'{')?;
    if j.eat(b'}')? {
        return Ok(corpus);
    }
    loop {
        let key = j.string()?;
        j.expect(b':')?;
        match key.as_str() {
            "rules" => {
                j.expect(b'[')?;
                if !j.eat(b']')? {
                    loop {
                        j.string_into(&mut corpus.rule_text)?;
                        corpus.rule_offs.push(corpus.rule_text.len() as u32);
                        if j.eat(b']')? {
                            break;
                        }
                        j.expect(b',')?;
                    }
                }
            }
            "queries" => {
                j.expect(b'[')?;
                if !j.eat(b']')? {
                    loop {
                        corpus
                            .queries
                            .push(parse_query(&mut j, &mut corpus.str_arena)?);
                        if j.eat(b']')? {
                            break;
                        }
                        j.expect(b',')?;
                    }
                }
            }
            "expected" => {
                j.expect(b'[')?;
                if !j.eat(b']')? {
                    loop {
                        corpus.expected.push(j.number_i64()? as i32);
                        if j.eat(b']')? {
                            break;
                        }
                        j.expect(b',')?;
                    }
                }
            }
            "expectedTargets" => {
                j.expect(b'[')?;
                if !j.eat(b']')? {
                    loop {
                        corpus.expected_targets.push(j.string()?);
                        if j.eat(b']')? {
                            break;
                        }
                        j.expect(b',')?;
                    }
                }
            }
            "subRules" => {
                j.expect(b'{')?;
                if !j.eat(b'}')? {
                    loop {
                        let name = j.string()?;
                        j.expect(b':')?;
                        let rules = parse_string_array(&mut j)?;
                        corpus.sub_rules.push((name, rules));
                        if j.eat(b'}')? {
                            break;
                        }
                        j.expect(b',')?;
                    }
                }
            }
            "providers" => {
                j.expect(b'{')?;
                if !j.eat(b'}')? {
                    loop {
                        let name = j.string()?;
                        j.expect(b':')?;
                        j.expect(b'{')?;
                        let mut behavior = String::new();
                        let mut payload = Vec::new();
                        if !j.eat(b'}')? {
                            loop {
                                let k = j.string()?;
                                j.expect(b':')?;
                                match k.as_str() {
                                    "behavior" => behavior = j.string()?,
                                    "payload" => payload = parse_string_array(&mut j)?,
                                    _ => j.skip_value()?,
                                }
                                if j.eat(b'}')? {
                                    break;
                                }
                                j.expect(b',')?;
                            }
                        }
                        corpus.providers.push((name, behavior, payload));
                        if j.eat(b'}')? {
                            break;
                        }
                        j.expect(b',')?;
                    }
                }
            }
            _ => j.skip_value()?,
        }
        if j.eat(b'}')? {
            break;
        }
        j.expect(b',')?;
    }
    Ok(corpus)
}

fn parse_string_array(j: &mut Json) -> Res<Vec<String>> {
    let mut out = Vec::new();
    j.expect(b'[')?;
    if !j.eat(b']')? {
        loop {
            out.push(j.string()?);
            if j.eat(b']')? {
                break;
            }
            j.expect(b',')?;
        }
    }
    Ok(out)
}

fn parse_query(j: &mut Json, arena: &mut Vec<u8>) -> Res<CorpusQuery> {
    let mut q = CorpusQuery {
        host_off: 0,
        host_len: 0,
        proc_off: 0,
        proc_len: 0,
        path_off: 0,
        path_len: 0,
        in_name_off: 0,
        in_name_len: 0,
        in_user_off: 0,
        in_user_len: 0,
        rematch_off: 0,
        rematch_len: 0,
        dst: Ip::INVALID,
        src: Ip::INVALID,
        dst_port: 0,
        src_port: 0,
        in_port: 0,
        dscp: 0,
        uid: 0,
        in_type: InType::Http,
        udp: false,
    };
    // 临时缓冲复用：字符串先解到 tmp，再小写写入 arena
    let mut tmp: Vec<u8> = Vec::new();
    j.expect(b'{')?;
    if j.eat(b'}')? {
        return Ok(q);
    }
    loop {
        let key = j.string()?;
        j.expect(b':')?;
        match key.as_str() {
            "host" | "process" | "processPath" => {
                tmp.clear();
                j.string_into(&mut tmp)?;
                let off = arena.len() as u32;
                lower_into(&tmp, arena);
                let len = arena.len() as u32 - off;
                match key.as_str() {
                    "host" => {
                        q.host_off = off;
                        q.host_len = len;
                    }
                    "process" => {
                        q.proc_off = off;
                        q.proc_len = len;
                    }
                    _ => {
                        q.path_off = off;
                        q.path_len = len;
                    }
                }
            }
            "dstIP" | "srcIP" => {
                let s = j.string()?;
                let ip = if s.is_empty() {
                    Ip::INVALID
                } else {
                    // Go harness 用 MustParseAddr，非法即 panic；这里报错退出
                    parse_addr(&s).ok_or_else(|| format!("invalid IP in query: {s:?}"))?
                };
                if key == "dstIP" {
                    q.dst = ip;
                } else {
                    q.src = ip;
                }
            }
            "dstPort" => q.dst_port = j.number_i64()? as u16,
            "srcPort" => q.src_port = j.number_i64()? as u16,
            "inPort" => q.in_port = j.number_i64()? as u16,
            "dscp" => q.dscp = j.number_i64()? as u8,
            "uid" => q.uid = j.number_i64()? as u32,
            "inType" => {
                let name = j.string()?;
                q.in_type = InType::from_name(&name)
                    .ok_or_else(|| format!("invalid inType in query: {name:?}"))?;
            }
            "inName" | "inUser" | "rematchName" => {
                tmp.clear();
                j.string_into(&mut tmp)?;
                let off = arena.len() as u32;
                arena.extend_from_slice(&tmp);
                let len = arena.len() as u32 - off;
                match key.as_str() {
                    "inName" => {
                        q.in_name_off = off;
                        q.in_name_len = len;
                    }
                    "inUser" => {
                        q.in_user_off = off;
                        q.in_user_len = len;
                    }
                    _ => {
                        q.rematch_off = off;
                        q.rematch_len = len;
                    }
                }
            }
            "network" => {
                // Go harness: 只有恰为 "udp" 才是 UDP，其余 TCP
                q.udp = j.string()? == "udp";
            }
            _ => j.skip_value()?,
        }
        if j.eat(b'}')? {
            break;
        }
        j.expect(b',')?;
    }
    Ok(q)
}

// ---------------------------------------------------------------------------
// 紧凑索引结构
// ---------------------------------------------------------------------------
