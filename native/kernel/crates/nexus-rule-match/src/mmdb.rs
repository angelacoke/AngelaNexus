//! Minimal MaxMind DB (.mmdb) reader for ASN lookups (IP-ASN / SRC-IP-ASN).
//!
//! Only what the rule engine needs: metadata (record size, node count,
//! ip version), binary search tree traversal, and decoding the
//! `autonomous_system_number` field of the data record. The whole file
//! is read into memory at load; lookups allocate nothing except the
//! returned ASN string.
//!
//! Semantics mirror mihomo: it opens `ASN.mmdb` (GeoLite2-ASN layout)
//! and compares the decimal string of `autonomous_system_number`
//! against the rule payload. A missing/unreadable database is a load
//! error so the host can fall back to the Go implementation instead of
//! silently never matching.

use std::path::Path;

use crate::{Ip, LoadError, Res};

const METADATA_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";

pub struct AsnDb {
    data: Vec<u8>,
    node_count: u32,
    record_size: u32, // bits per record: 24, 28 or 32
    ip_version: u32,  // 4 or 6
    search_tree_size: usize,
}

impl AsnDb {
    pub fn load(data_dir: &Path) -> Res<AsnDb> {
        let path = data_dir.join("ASN.mmdb");
        let data = std::fs::read(&path).map_err(|e| {
            LoadError::invalid(format!(
                "IP-ASN rule needs ASN.mmdb in data dir ({}): {e}",
                path.display()
            ))
        })?;
        Self::from_bytes(data)
    }

    fn from_bytes(data: Vec<u8>) -> Res<AsnDb> {
        let meta_start = find_metadata(&data)
            .ok_or_else(|| LoadError::invalid("ASN.mmdb: metadata marker not found"))?;
        let (meta, _) = decode(&data, meta_start, 0)?;
        let get_u32 = |key: &str| -> Res<u32> {
            match map_get(&meta, key) {
                Some(Value::UInt(v)) => Ok(*v as u32),
                _ => Err(LoadError::invalid(format!(
                    "ASN.mmdb: metadata missing {key}"
                ))),
            }
        };
        let node_count = get_u32("node_count")?;
        let record_size = get_u32("record_size")?;
        let ip_version = get_u32("ip_version")?;
        if !matches!(record_size, 24 | 28 | 32) {
            return Err(LoadError::invalid(format!(
                "ASN.mmdb: unsupported record_size {record_size}"
            )));
        }
        let node_byte_size = (record_size as usize) / 4;
        let search_tree_size = node_count as usize * node_byte_size;
        if search_tree_size + 16 > data.len() {
            return Err(LoadError::invalid("ASN.mmdb: truncated search tree"));
        }
        Ok(AsnDb {
            data,
            node_count,
            record_size,
            ip_version,
            search_tree_size,
        })
    }

    fn read_node(&self, node: u32, right: bool) -> u32 {
        let node_byte_size = (self.record_size as usize) / 4;
        let base = node as usize * node_byte_size;
        let d = &self.data;
        match self.record_size {
            24 => {
                let off = base + if right { 3 } else { 0 };
                ((d[off] as u32) << 16) | ((d[off + 1] as u32) << 8) | d[off + 2] as u32
            }
            28 => {
                let mid = d[base + 3] as u32;
                if right {
                    ((mid & 0x0f) << 24)
                        | ((d[base + 4] as u32) << 16)
                        | ((d[base + 5] as u32) << 8)
                        | d[base + 6] as u32
                } else {
                    ((mid & 0xf0) << 20)
                        | ((d[base] as u32) << 16)
                        | ((d[base + 1] as u32) << 8)
                        | d[base + 2] as u32
                }
            }
            _ => {
                // 32
                let off = base + if right { 4 } else { 0 };
                ((d[off] as u32) << 24)
                    | ((d[off + 1] as u32) << 16)
                    | ((d[off + 2] as u32) << 8)
                    | d[off + 3] as u32
            }
        }
    }

    /// Decimal ASN string for `ip`, or None when the database has no
    /// record (mihomo then treats the rule as not matching).
    pub fn lookup_asn(&self, ip: Ip) -> Option<String> {
        // Build the 128-bit key the way maxminddb-go does: IPv4 queries
        // against an IPv6 tree are looked up as ::ffff:a.b.c.d.
        let (key, bits): (u128, u32) = match (self.ip_version, ip.fam) {
            (6, 4) => (0xffff_0000_0000u128 | ip.v, 128),
            (6, 6) => (ip.v, 128),
            (4, 4) => ((ip.v as u32 as u128) << 96, 32),
            (4, 6) => {
                // IPv6 query in an IPv4 tree: only 4in6 can resolve.
                if ip.v >> 32 == 0xffff {
                    (((ip.v as u32) as u128) << 96, 32)
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        let mut node: u32 = 0;
        for i in 0..bits {
            if node >= self.node_count {
                break;
            }
            let bit = ((key >> (127 - i)) & 1) == 1;
            node = self.read_node(node, bit);
        }
        if node <= self.node_count {
            return None; // empty record (== node_count) or internal node
        }
        // Stored record = node_count + 16 (separator) + data-section offset;
        // absolute offset = tree size + separator + data offset.
        let data_off = self.search_tree_size + (node - self.node_count) as usize;
        if data_off >= self.data.len() {
            return None;
        }
        let (value, _) = decode(&self.data, data_off, self.search_tree_size + 16).ok()?;
        match map_get(&value, "autonomous_system_number") {
            Some(Value::UInt(v)) => Some(v.to_string()),
            _ => None,
        }
    }
}

fn find_metadata(data: &[u8]) -> Option<usize> {
    // Metadata sits at the end; search the last 128 KiB like maxminddb.
    let start = data.len().saturating_sub(128 * 1024);
    let hay = &data[start..];
    let pos = hay
        .windows(METADATA_MARKER.len())
        .rposition(|w| w == METADATA_MARKER)?;
    Some(start + pos + METADATA_MARKER.len())
}

enum Value {
    UInt(u128),
    Str(String),
    Map(Vec<(String, Value)>),
    Other,
}

fn map_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// Decode one MMDB data value at `off`. Pointers are resolved against
/// `pointer_base` (start of the data section; 0 for metadata, where
/// pointers do not occur in practice but resolve relative to metadata
/// start in the reference readers — we pass the metadata offset base
/// implicitly by decoding metadata with base = meta_start... see below).
fn decode(data: &[u8], off: usize, pointer_base: usize) -> Res<(Value, usize)> {
    decode_depth(data, off, pointer_base, 0)
}

fn decode_depth(data: &[u8], off: usize, pointer_base: usize, depth: u32) -> Res<(Value, usize)> {
    if depth > 64 || off >= data.len() {
        return Err(LoadError::invalid("ASN.mmdb: corrupt data section"));
    }
    let ctrl = data[off];
    let mut pos = off + 1;
    let mut ty = ctrl >> 5;
    let mut size = (ctrl & 0x1f) as usize;
    if ty == 0 {
        // extended type
        if pos >= data.len() {
            return Err(LoadError::invalid("ASN.mmdb: truncated extended type"));
        }
        ty = data[pos] + 7;
        pos += 1;
    }
    if ty == 1 {
        // pointer: size bits encode pointer size class
        let psize = (size >> 3) & 0x3;
        let base = (size & 0x7) << (8 * (psize + 1));
        let mut ptr = base;
        for i in 0..=psize {
            if pos + i >= data.len() {
                return Err(LoadError::invalid("ASN.mmdb: truncated pointer"));
            }
            ptr |= (data[pos + i] as usize) << (8 * (psize - i));
        }
        if psize == 2 {
            ptr += 526336;
        } else if psize == 1 {
            ptr += 2048;
        }
        let consumed = pos + psize + 1 - off;
        let (value, _) = decode_depth(data, pointer_base + ptr, pointer_base, depth + 1)?;
        return Ok((value, consumed));
    }
    // size decoding for non-pointer types
    match size {
        29 => {
            size = 29 + read_be(data, pos, 1)? as usize;
            pos += 1;
        }
        30 => {
            size = 285 + read_be(data, pos, 2)? as usize;
            pos += 2;
        }
        31 => {
            size = 65821 + read_be(data, pos, 3)? as usize;
            pos += 3;
        }
        _ => {}
    }
    match ty {
        2 => {
            // utf8_string
            let end = pos + size;
            if end > data.len() {
                return Err(LoadError::invalid("ASN.mmdb: truncated string"));
            }
            Ok((
                Value::Str(String::from_utf8_lossy(&data[pos..end]).into_owned()),
                end - off,
            ))
        }
        5 | 6 | 9 => {
            // uint16 / uint32 / uint64 (size = byte count)
            let v = read_be(data, pos, size)?;
            Ok((Value::UInt(v), pos + size - off))
        }
        10 => {
            // uint128
            let mut v: u128 = 0;
            for i in 0..size.min(16) {
                if pos + i >= data.len() {
                    return Err(LoadError::invalid("ASN.mmdb: truncated uint128"));
                }
                v = (v << 8) | data[pos + i] as u128;
            }
            Ok((Value::UInt(v), pos + size - off))
        }
        7 => {
            // map: size = entry count
            let mut entries = Vec::with_capacity(size.min(1024));
            let mut cur = pos;
            for _ in 0..size {
                let (k, used) = decode_depth(data, cur, pointer_base, depth + 1)?;
                cur += used;
                let (v, used) = decode_depth(data, cur, pointer_base, depth + 1)?;
                cur += used;
                if let Value::Str(key) = k {
                    entries.push((key, v));
                }
            }
            Ok((Value::Map(entries), cur - off))
        }
        11 => {
            // array: skip elements
            let mut cur = pos;
            for _ in 0..size {
                let (_, used) = decode_depth(data, cur, pointer_base, depth + 1)?;
                cur += used;
            }
            Ok((Value::Other, cur - off))
        }
        14 => Ok((Value::Other, pos - off)), // boolean: size is the value
        _ => {
            // bytes(4), double(3), float(15), int32(8), container(12),
            // end marker(13): size = byte count to skip
            let end = pos + size;
            if end > data.len() {
                return Err(LoadError::invalid("ASN.mmdb: truncated value"));
            }
            Ok((Value::Other, end - off))
        }
    }
}

fn read_be(data: &[u8], pos: usize, n: usize) -> Res<u128> {
    if pos + n > data.len() || n > 16 {
        return Err(LoadError::invalid("ASN.mmdb: truncated number"));
    }
    let mut v: u128 = 0;
    for i in 0..n {
        v = (v << 8) | data[pos + i] as u128;
    }
    Ok(v)
}
