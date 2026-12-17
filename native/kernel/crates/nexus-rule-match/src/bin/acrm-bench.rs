//! Corpus check/bench binary: reproduces the desktop A/B methodology
//! (angelaclash-core docs/evidence/rule-match-method-2026-12-16.md) against a golden
//! corpus produced by the mihomo Go harness.
//!
//! Usage:
//!   acrm-bench check <data-dir> <corpus-golden.json>
//!   acrm-bench bench <data-dir> <corpus.json> <rounds>

use std::path::PathBuf;
use std::time::Instant;

use nexus_rule_match::corpus::parse_corpus;
use nexus_rule_match::RuleSet;

#[cfg(windows)]
fn rss_kb() -> i64 {
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "psapi")]
    extern "system" {
        fn GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    extern "system" {
        fn GetCurrentProcess() -> isize;
    }
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };
    let ok = unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb)
    };
    if ok == 0 {
        return -1;
    }
    (counters.working_set_size / 1024) as i64
}

#[cfg(not(windows))]
fn rss_kb() -> i64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return -1;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            if let Some(v) = rest.split_whitespace().next() {
                return v.parse().unwrap_or(-1);
            }
        }
    }
    -1
}

#[cfg(windows)]
fn cpu_ticks() -> i64 {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(
            process: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    let (mut c, mut e, mut k, mut u) = (
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
    );
    let ok = unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u)
    };
    if ok == 0 {
        return 0;
    }
    // FILETIME unit is 100ns; convert to 100 ticks/sec
    let total_100ns = ((k.high as i64) << 32 | k.low as i64) + ((u.high as i64) << 32 | u.low as i64);
    total_100ns / 100_000
}

#[cfg(not(windows))]
fn cpu_ticks() -> i64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0;
    };
    let fields: Vec<&str> = stat.split_whitespace().collect();
    let ut: i64 = fields.get(13).and_then(|s| s.parse().ok()).unwrap_or(0);
    let st: i64 = fields.get(14).and_then(|s| s.parse().ok()).unwrap_or(0);
    ut + st // 100 ticks/sec
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: acrm-bench <check|bench> <data-dir> <corpus.json> [rounds]");
        std::process::exit(2);
    }
    let mode = args[1].as_str();
    let data_dir = PathBuf::from(&args[2]);
    let bytes = std::fs::read(&args[3]).unwrap_or_else(|e| {
        eprintln!("read corpus: {e}");
        std::process::exit(2);
    });
    let rss_before = rss_kb();
    let corpus = parse_corpus(&bytes).unwrap_or_else(|e| {
        eprintln!("parse corpus: {e}");
        std::process::exit(2);
    });
    let t0 = Instant::now();
    let set = RuleSet::load(&corpus.rules(), &corpus.load_options(data_dir)).unwrap_or_else(|e| {
        eprintln!("load rules: {e}");
        std::process::exit(2);
    });
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let rss_after = rss_kb();

    match mode {
        "check" => {
            let mut mismatches = 0usize;
            for (i, q) in corpus.queries.iter().enumerate() {
                let got = set.match_query(&q.to_query(&corpus));
                let got_idx = got.as_ref().map(|m| m.index as i32).unwrap_or(-1);
                let got_target = got.as_ref().map(|m| m.target).unwrap_or("");
                let want_idx = corpus.expected.get(i).copied().unwrap_or(-1);
                let want_target = corpus
                    .expected_targets
                    .get(i)
                    .map(|s| s.as_str())
                    .unwrap_or("");
                if got_idx != want_idx
                    || (!corpus.expected_targets.is_empty() && got_target != want_target)
                {
                    mismatches += 1;
                    if mismatches <= 10 {
                        eprintln!(
                            "mismatch query {i}: got ({got_idx},{got_target:?}) want ({want_idx},{want_target:?})"
                        );
                    }
                }
            }
            println!(
                "CHECK rules={} queries={} mismatches={} loadMs={:.1} rssDeltaKB={}",
                set.rule_count(),
                corpus.queries.len(),
                mismatches,
                load_ms,
                rss_after - rss_before
            );
            std::process::exit(if mismatches == 0 { 0 } else { 1 });
        }
        "bench" => {
            let rounds: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(10);
            // warmup
            let mut sink: i64 = 0;
            for q in &corpus.queries {
                if let Some(m) = set.match_query(&q.to_query(&corpus)) {
                    sink += m.index as i64;
                }
            }
            let cpu0 = cpu_ticks();
            let start = Instant::now();
            let mut lat: Vec<u64> = Vec::with_capacity(rounds * corpus.queries.len());
            for _ in 0..rounds {
                for q in &corpus.queries {
                    let s = Instant::now();
                    if let Some(m) = set.match_query(&q.to_query(&corpus)) {
                        sink += m.index as i64;
                    }
                    lat.push(s.elapsed().as_nanos() as u64);
                }
            }
            let wall = start.elapsed();
            let cpu_sec = (cpu_ticks() - cpu0) as f64 / 100.0;
            lat.sort_unstable();
            let n = lat.len();
            println!(
                "BENCH rust rules={} queries={} rounds={} loadMs={:.1} rssBeforeKB={} rssAfterKB={} rssDeltaKB={} wallSec={:.3} cpuSec={:.3} qps={:.0} p50ns={} p99ns={} sink={}",
                set.rule_count(),
                corpus.queries.len(),
                rounds,
                load_ms,
                rss_before,
                rss_after,
                rss_after - rss_before,
                wall.as_secs_f64(),
                cpu_sec,
                n as f64 / wall.as_secs_f64(),
                lat[n / 2],
                lat[n * 99 / 100],
                sink
            );
        }
        _ => {
            eprintln!("unknown mode {mode:?}");
            std::process::exit(2);
        }
    }
}
