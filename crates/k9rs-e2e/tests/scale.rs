//! Scale benchmark and regression guard against the fake API server
//! (`cargo xtask bench --fake`). Ignored by default: build with `--release`.
#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use k9rs_e2e::pty::k9rs_binary;
use k9rs_e2e::scale::{Report, markdown, measure};

fn pod_counts(default: &str) -> Vec<usize> {
    std::env::var("K9RS_SCALE_PODS")
        .unwrap_or_else(|_| default.into())
        .split(',')
        .filter_map(|v| v.trim().parse().ok())
        .filter(|n| *n >= 5000)
        .collect()
}

#[test]
#[ignore = "benchmark: run with `cargo xtask bench --fake`"]
fn scale_report() {
    if cfg!(debug_assertions) {
        println!("SKIP: run with --release");
        return;
    }
    let Some(bin) = k9rs_binary() else { return };
    let out = std::env::var_os("K9RS_BENCH_OUT").map(PathBuf::from);
    let mut reports: Vec<Report> = Vec::new();
    for pods in pod_counts("50000,100000") {
        let report = measure(&bin, pods, Duration::from_secs(30));
        println!("BENCH {}", report.to_json());
        reports.push(report);
        // Written after every size: a larger one may run out of memory.
        if let Some(dir) = &out {
            save(dir, &reports);
        }
    }
    println!("{}", markdown(&reports));
}

/// Append the newest report to `fake.jsonl` and rewrite `fake.md`.
fn save(dir: &Path, reports: &[Report]) {
    std::fs::create_dir_all(dir).expect("create bench dir");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("fake.jsonl"))
        .expect("open results");
    if let Some(r) = reports.last() {
        writeln!(f, "{}", r.to_json()).expect("write results");
    }
    std::fs::write(dir.join("fake.md"), markdown(reports)).expect("write summary");
}

/// Budgets several times above the numbers in `docs/performance.md`, so only a
/// real regression (quadratic work, a relist, a full copy per event) trips them.
/// Run it with `cargo xtask bench --fake --guard`.
#[test]
#[ignore = "release-only regression guard"]
fn regression_budgets() {
    if cfg!(debug_assertions) {
        println!("SKIP: run with --release");
        return;
    }
    let Some(bin) = k9rs_binary() else { return };
    let r = measure(&bin, 20_000, Duration::from_secs(5));
    println!("BENCH {}", r.to_json());
    assert!(r.sync_to_rows_ms < 2000.0, "sync -> rows: {r:?}");
    assert!(r.filter_max_ms < 500.0, "filter: {r:?}");
    assert!(r.step_p95_ms < 150.0, "cursor step: {r:?}");
    assert!(
        r.churn_step_p95_ms < 300.0,
        "cursor step under churn: {r:?}"
    );
    assert!(r.scroll_fps > 15.0, "scroll: {r:?}");
    assert!(r.churn_cpu_pct < 100.0, "churn CPU: {r:?}");
    // Objects kept parsed (about 500 MiB here) would exceed this.
    assert!(r.rss_end_mib < 450.0, "memory: {r:?}");
    assert_eq!(r.list_requests_steady, 0, "relisted in steady state");
}
