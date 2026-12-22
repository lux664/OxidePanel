//! Search speed over the full index. Ignored by default (timings depend on
//! the machine and need `--release`):
//!
//! `cargo test -p op-core --release --test speed -- --ignored --nocapture`

#![allow(clippy::print_stdout)]

use op_core::SearchIndex;
use op_core::index::WINDOWS_ENTRIES;
use std::time::{Duration, Instant};

const QUERIES: &[&str] = &[
    "wifi",
    "change dns",
    "uninstall app",
    "path variable",
    "startup apps",
    "mouse speed",
    "default printer",
    "time zone",
    "bluetooth",
    "uac",
    "windows update",
    "display resolution",
    "how to change the default browser",
];

/// Queries with a typo: they take the second, slower pass.
const TYPO_QUERIES: &[&str] = &["blutooth", "netwrok adapters", "keybord layout", "printr"];

fn keystrokes(q: &str) -> impl Iterator<Item = &str> {
    q.char_indices().skip(1).map(|(i, _)| &q[..i]).chain([q])
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() - 1) as f64 * p) as usize]
}

#[test]
#[ignore = "timing; run with --release"]
fn search_and_build_speed() {
    // Build.
    let mut builds = Vec::new();
    for _ in 0..50 {
        let t = Instant::now();
        let idx = SearchIndex::new(WINDOWS_ENTRIES.iter().copied());
        builds.push(t.elapsed());
        std::hint::black_box(&idx);
    }
    builds.sort();
    println!(
        "index build, {} entries: median {:?}, max {:?}",
        WINDOWS_ENTRIES.len(),
        percentile(&builds, 0.5),
        builds.last().unwrap()
    );

    // Every keystroke of every query: "w", "wi", "wif", "wifi", ...
    let idx = SearchIndex::new(WINDOWS_ENTRIES.iter().copied());
    for (label, queries) in [("exact", QUERIES), ("with a typo", TYPO_QUERIES)] {
        for _ in 0..3 {
            for q in queries {
                for k in keystrokes(q) {
                    std::hint::black_box(idx.search(k, 12));
                }
            }
        }
        let mut times = Vec::new();
        for _ in 0..20 {
            for q in queries {
                for k in keystrokes(q) {
                    let t = Instant::now();
                    std::hint::black_box(idx.search(k, 12));
                    times.push(t.elapsed());
                }
            }
        }
        times.sort();
        println!(
            "search per keystroke ({label}), {} samples: median {:?}, p95 {:?}, p99 {:?}, max {:?}",
            times.len(),
            percentile(&times, 0.5),
            percentile(&times, 0.95),
            percentile(&times, 0.99),
            times.last().unwrap()
        );
    }
    // A tenfold index: the same entries ten times over.
    let big: Vec<_> = (0..10)
        .flat_map(|_| WINDOWS_ENTRIES.iter().copied())
        .collect();
    let big = SearchIndex::new(big);
    let mut times = Vec::new();
    for q in QUERIES {
        for k in keystrokes(q) {
            let t = Instant::now();
            std::hint::black_box(big.search(k, 12));
            times.push(t.elapsed());
        }
    }
    times.sort();
    println!(
        "search per keystroke over {} entries: median {:?}, p95 {:?}, max {:?}",
        big.len(),
        percentile(&times, 0.5),
        percentile(&times, 0.95),
        times.last().unwrap()
    );
}
