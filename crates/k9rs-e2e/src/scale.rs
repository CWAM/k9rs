//! Scale measurements of the real `k9rs` binary against [`k9rs_fakeapi`]
//! holding tens of thousands of pods (`cargo xtask bench --fake`).
//!
//! The fake server runs inside the test process; `k9rs` runs as a separate
//! process in a pseudo-terminal, so its CPU time and RSS are read from
//! `/proc/<pid>` (Linux only; zero elsewhere).

#![expect(
    clippy::cast_precision_loss,
    reason = "measurements are small numbers; the float casts lose nothing that matters"
)]

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use k9rs_fakeapi::{FakeApi, Options};
use k9rs_tui::log_view::strip_ansi;
use serde_json::{Value, json};

use crate::pty::{ROWS, Term};

/// What one run measured. Times are milliseconds.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Synthetic pods served (the fixtures add a few more).
    pub pods: usize,
    /// Launch until the first pod rows are on screen.
    pub launch_to_rows_ms: f64,
    /// Watch sync (initial list complete) until the first pod rows are drawn.
    pub sync_to_rows_ms: f64,
    /// Watch sync until every row is rendered and handed to the view (the first
    /// screens are drawn before that).
    pub sync_to_full_ms: f64,
    /// Launch until the watch synced.
    pub launch_to_sync_ms: f64,
    /// Resident set after loading, MiB.
    pub rss_loaded_mib: f64,
    /// Resident set at the end (after filtering, scrolling and churn), MiB.
    pub rss_end_mib: f64,
    /// Peak resident set while a second view of the loaded pods opened (a
    /// split pane, which subscribes to the watch that is already synced).
    pub rss_second_view_peak_mib: f64,
    /// Resident set with that second view open.
    pub rss_second_view_mib: f64,
    /// Slowest keystroke-to-screen time while typing a filter.
    pub filter_max_ms: f64,
    /// Mean keystroke-to-screen time while typing a filter.
    pub filter_mean_ms: f64,
    /// Mean keystroke-to-screen time while deleting it again, when every row
    /// has to be looked at.
    pub filter_back_mean_ms: f64,
    /// Median time from `j` to the screen changing.
    pub step_p50_ms: f64,
    /// 95th percentile of the same.
    pub step_p95_ms: f64,
    /// Frames per second while `j` is held (1000 keys at 60 Hz).
    pub scroll_fps: f64,
    /// Time from the last of those keys until the screen stops changing.
    pub scroll_lag_ms: f64,
    /// Time to page 1000 rows down with `PgDn`.
    pub page_1000_ms: f64,
    /// CPU of `k9rs` while idle, percent of one core.
    pub idle_cpu_pct: f64,
    /// CPU of `k9rs` under 100 pod updates per second, percent of one core.
    pub churn_cpu_pct: f64,
    /// Frames per second drawn during churn.
    pub churn_fps: f64,
    /// Median `j` latency during churn.
    pub churn_step_p50_ms: f64,
    /// 95th percentile of the same.
    pub churn_step_p95_ms: f64,
    /// Pod `LIST` requests (pages) until the view was loaded.
    pub list_requests_initial: u64,
    /// `LIST` requests after that, during the whole run, of anything but
    /// `metrics.k8s.io` (which has no watch and is polled).
    pub list_requests_steady: u64,
    /// `LIST` polls of `metrics.k8s.io` after loading.
    pub metrics_polls: u64,
    /// `WATCH` requests of pods over the whole run.
    pub pod_watch_requests: u64,
}

impl Report {
    /// One JSON object (one line of the JSONL results).
    pub fn to_json(&self) -> Value {
        let r = |v: f64| (v * 10.0).round() / 10.0;
        json!({
            "bench": "fake_scale",
            "pods": self.pods,
            "launch_to_sync_ms": r(self.launch_to_sync_ms),
            "launch_to_rows_ms": r(self.launch_to_rows_ms),
            "sync_to_rows_ms": r(self.sync_to_rows_ms),
            "sync_to_full_ms": r(self.sync_to_full_ms),
            "rss_loaded_mib": r(self.rss_loaded_mib),
            "rss_end_mib": r(self.rss_end_mib),
            "rss_second_view_peak_mib": r(self.rss_second_view_peak_mib),
            "rss_second_view_mib": r(self.rss_second_view_mib),
            "filter_mean_ms": r(self.filter_mean_ms),
            "filter_max_ms": r(self.filter_max_ms),
            "filter_back_mean_ms": r(self.filter_back_mean_ms),
            "step_p50_ms": r(self.step_p50_ms),
            "step_p95_ms": r(self.step_p95_ms),
            "scroll_fps": r(self.scroll_fps),
            "scroll_lag_ms": r(self.scroll_lag_ms),
            "page_1000_ms": r(self.page_1000_ms),
            "idle_cpu_pct": r(self.idle_cpu_pct),
            "churn_cpu_pct": r(self.churn_cpu_pct),
            "churn_fps": r(self.churn_fps),
            "churn_step_p50_ms": r(self.churn_step_p50_ms),
            "churn_step_p95_ms": r(self.churn_step_p95_ms),
            "list_requests_initial": self.list_requests_initial,
            "list_requests_steady": self.list_requests_steady,
            "metrics_polls": self.metrics_polls,
            "pod_watch_requests": self.pod_watch_requests,
            "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        })
    }
}

/// A markdown table with one column per report.
pub fn markdown(reports: &[Report]) -> String {
    let rows: Vec<Vec<(String, String)>> = reports
        .iter()
        .map(|r| {
            r.to_json()
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| !matches!(k.as_str(), "bench" | "pods" | "profile"))
                .map(|(k, v)| (k.clone(), v.to_string()))
                .collect()
        })
        .collect();
    let mut out = String::from("| metric |");
    for r in reports {
        let _ = write!(out, " {} pods |", r.pods);
    }
    out.push_str("\n|---|");
    out.push_str(&"--:|".repeat(reports.len()));
    if let Some(first) = rows.first() {
        for (i, (name, _)) in first.iter().enumerate() {
            let _ = write!(out, "\n| {name} |");
            for r in &rows {
                let _ = write!(out, " {} |", r[i].1);
            }
        }
    }
    out.push('\n');
    out
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn rss_mib(pid: u32) -> f64 {
    status_mib(pid, "VmRSS:")
}

/// A `kB` field of `/proc/<pid>/status`, in MiB.
fn status_mib(pid: u32, key: &str) -> f64 {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok())
        })
        .map_or(0.0, |kib| kib / 1024.0)
}

/// CPU seconds used so far (`utime + stime`, assuming the usual 100 ticks/s).
fn cpu_secs(pid: u32) -> f64 {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return 0.0;
    };
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return 0.0;
    };
    let ticks: f64 = rest
        .split_whitespace()
        .skip(11)
        .take(2)
        .filter_map(|v| v.parse::<f64>().ok())
        .sum();
    ticks / 100.0
}

/// Poll every millisecond until `done`; returns the elapsed time.
fn time_until(what: &str, term: &Term, done: impl Fn(&Term) -> bool) -> Duration {
    let start = Instant::now();
    while !done(term) {
        assert!(
            start.elapsed() < Duration::from_mins(2),
            "timed out: {what}\n{}",
            term.screen()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    start.elapsed()
}

/// Wait until nothing is drawn for `quiet`, except the 1 s clock tick.
fn settle(term: &Term, quiet: Duration) {
    let start = Instant::now();
    let mut last = (term.screen_formatted(), Instant::now());
    while last.1.elapsed() < quiet && start.elapsed() < Duration::from_mins(1) {
        std::thread::sleep(Duration::from_millis(5));
        let now = term.screen_formatted();
        if now != last.0 {
            last = (now, Instant::now());
        }
    }
}

/// Pod rows on screen.
fn pod_lines(screen: &str) -> impl Iterator<Item = &str> {
    screen
        .lines()
        .filter(|l| l.contains("load-") && l.contains("synthetic-"))
}

/// `at_us` of the first `profile` log event with this message.
fn log_stamp(log: &Path, message: &str, at_least: u64) -> Option<u64> {
    let text = std::fs::read_to_string(log).ok()?;
    text.lines()
        .filter(|l| l.contains(message))
        .filter(|l| field(l, "rows=").is_some_and(|r| r >= at_least))
        .find_map(|l| field(l, "at_us="))
}

fn field(line: &str, key: &str) -> Option<u64> {
    let plain = strip_ansi(line);
    let rest = &plain[plain.find(key)? + key.len()..];
    rest.split_whitespace().next()?.parse().ok()
}

fn percentile(values: &mut [f64], p: usize) -> f64 {
    values.sort_by(f64::total_cmp);
    values
        .get((values.len() * p / 100).min(values.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0)
}

/// One `j` at a time, waiting for the cursor line to move.
fn step_latencies(term: &mut Term, steps: usize) -> Vec<f64> {
    (0..steps)
        .map(|_| {
            let before = term.screen_formatted();
            term.send("j");
            ms(time_until("cursor step", term, |t| {
                t.screen_formatted() != before
            }))
        })
        .collect()
}

/// Run the whole scenario with `pods` synthetic pods and `churn` of updates.
///
/// # Panics
/// Panics if the server or the binary cannot be started or a step times out.
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
pub fn measure(bin: &Path, pods: usize, churn: Duration) -> Report {
    let api = FakeApi::start_blocking(Options {
        pods,
        ..Options::default()
    })
    .expect("start fake API");
    let dir = tempfile::tempdir().expect("tempdir");
    let kubeconfig = dir.path().join("kubeconfig");
    api.write_kubeconfig(&kubeconfig).expect("kubeconfig");
    let log = dir.path().join("k9rs.log");
    let mut report = Report {
        pods,
        ..Report::default()
    };
    let rows = pods as u64;

    let log_arg = log.display().to_string();
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(0));
    let launched = Instant::now();
    let mut term = Term::spawn_with(bin, &kubeconfig, &["-A", "--log-file", &log_arg], |_| {
        let mut env = vec![("K9RS_PROFILE".into(), "1".into())];
        // To compare allocator settings: the child's environment is cleared.
        if let Ok(v) = std::env::var("MALLOC_ARENA_MAX") {
            env.push(("MALLOC_ARENA_MAX".into(), v));
        }
        env
    });
    let pid = term.pid().expect("pid");
    // Wide enough that pod names are not truncated next to the metrics columns.
    term.resize(ROWS, 220);
    time_until("first rows", &term, |t| pod_lines(&t.screen()).count() > 5);
    report.launch_to_rows_ms = ms(launched.elapsed());
    settle(&term, Duration::from_millis(1500));
    let synced = log_stamp(&log, "watch synced", rows);
    let drawn = log_stamp(&log, "first rows drawn", 1);
    if let (Some(s), Some(d)) = (synced, drawn) {
        report.launch_to_sync_ms = s.saturating_sub(wall) as f64 / 1000.0;
        report.sync_to_rows_ms = d.saturating_sub(s) as f64 / 1000.0;
    }
    if let (Some(s), Some(f)) = (synced, log_stamp(&log, "flush", rows)) {
        report.sync_to_full_ms = f.saturating_sub(s) as f64 / 1000.0;
    }
    std::thread::sleep(Duration::from_secs(5));
    report.rss_loaded_mib = rss_mib(pid);
    let cpu = cpu_secs(pid);
    std::thread::sleep(Duration::from_secs(10));
    report.idle_cpu_pct = (cpu_secs(pid) - cpu) / 10.0 * 100.0;
    let initial = api.request_counts();
    report.list_requests_initial = initial.get("pods").map_or(0, |c| c.list);
    let lists = |counts: &std::collections::BTreeMap<String, k9rs_fakeapi::RequestCount>,
                 metrics: bool| {
        counts
            .iter()
            .filter(|(k, _)| k.ends_with(".metrics.k8s.io") == metrics)
            .map(|(_, c)| c.list)
            .sum::<u64>()
    };

    // Filter: every keystroke after the prefix narrows the visible rows. The
    // leading zero keeps the pattern from matching the `app=synthetic-N` label,
    // which is part of the (wide) row text.
    term.send("/");
    std::thread::sleep(Duration::from_millis(200));
    term.send("synthetic-0");
    settle(&term, Duration::from_millis(500));
    let mut typed = String::from("synthetic-0");
    let mut filter = Vec::new();
    for c in ["4", "9", "9", "7"] {
        typed.push_str(c);
        term.send(c);
        filter.push(ms(time_until("filter result", &term, |t| {
            let s = t.screen();
            let mut lines = pod_lines(&s).peekable();
            lines.peek().is_some() && lines.all(|l| l.contains(&typed))
        })));
        settle(&term, Duration::from_millis(300));
    }
    report.filter_max_ms = filter.iter().copied().fold(0.0, f64::max);
    report.filter_mean_ms = filter.iter().sum::<f64>() / filter.len() as f64;
    let mut back = Vec::new();
    // Two only: after that the wider results all fill the screen alike.
    for _ in 0..2 {
        let before = pod_lines(&term.screen()).count();
        term.send("\x7f");
        back.push(ms(time_until("wider filter result", &term, |t| {
            pod_lines(&t.screen()).count() > before
        })));
        settle(&term, Duration::from_millis(300));
    }
    report.filter_back_mean_ms = back.iter().sum::<f64>() / back.len() as f64;
    term.send("\x1b");
    settle(&term, Duration::from_millis(700));

    // Scrolling.
    term.send("g");
    settle(&term, Duration::from_millis(300));
    let mut steps = step_latencies(&mut term, 100);
    report.step_p50_ms = percentile(&mut steps, 50);
    report.step_p95_ms = percentile(&mut steps, 95);

    let frames = term.frames();
    let start = Instant::now();
    for i in 0..1000_u32 {
        term.send("j");
        let due = Duration::from_micros(u64::from(i + 1) * 16_667);
        std::thread::sleep(due.saturating_sub(start.elapsed()));
    }
    let held = start.elapsed();
    report.scroll_fps = (term.frames() - frames) as f64 / held.as_secs_f64();
    let after = Instant::now();
    settle(&term, Duration::from_millis(400));
    report.scroll_lag_ms = ms(after.elapsed().saturating_sub(Duration::from_millis(400)));

    term.send("g");
    settle(&term, Duration::from_millis(300));
    let page = usize::from(ROWS).saturating_sub(10).max(1);
    let start = Instant::now();
    for _ in 0..1000_usize.div_ceil(page) {
        term.send("\x1b[6~");
        std::thread::sleep(Duration::from_millis(1));
    }
    settle(&term, Duration::from_millis(400));
    report.page_1000_ms = ms(start.elapsed().saturating_sub(Duration::from_millis(400)));

    // Churn: 100 updates per second on random pods.
    term.send("g");
    settle(&term, Duration::from_millis(300));
    let store = api.store().clone();
    let res = store.find("", "v1", "pods").expect("pods resource");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let updater = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let mut n = 0_u64;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                let i = usize::try_from(n * 7919).unwrap_or(0) % pods;
                let ns = format!("load-{}", i % 10);
                let name = format!("synthetic-{i:05}");
                let _ = store.update(&res, Some(&ns), &name, |p| {
                    // Pending pods have no containers to restart.
                    if let Some(c) = p.pointer_mut("/status/containerStatuses/0") {
                        c["restartCount"] = json!(n % 9);
                    }
                    Ok(())
                });
                n += 1;
                let due = Duration::from_millis(n * 10);
                std::thread::sleep(due.saturating_sub(start.elapsed()));
            }
        })
    };
    std::thread::sleep(Duration::from_secs(1));
    let (cpu, frames, start) = (cpu_secs(pid), term.frames(), Instant::now());
    std::thread::sleep(churn);
    let secs = start.elapsed().as_secs_f64();
    report.churn_cpu_pct = (cpu_secs(pid) - cpu) / secs * 100.0;
    report.churn_fps = (term.frames() - frames) as f64 / secs;
    let mut steps = step_latencies(&mut term, 60);
    report.churn_step_p50_ms = percentile(&mut steps, 50);
    report.churn_step_p95_ms = percentile(&mut steps, 95);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = updater.join();

    report.rss_end_mib = rss_mib(pid);
    let end = api.request_counts();
    report.list_requests_steady = lists(&end, false) - lists(&initial, false);
    report.metrics_polls = lists(&end, true) - lists(&initial, true);
    report.pod_watch_requests = end.get("pods").map_or(0, |c| c.watch);
    // Reset the peak (`VmHWM`), then split the view.
    let _ = std::fs::write(format!("/proc/{pid}/clear_refs"), "5");
    term.send("\x1bv");
    settle(&term, Duration::from_secs(3));
    report.rss_second_view_peak_mib = status_mib(pid, "VmHWM:");
    report.rss_second_view_mib = rss_mib(pid);
    if let Some(to) = std::env::var_os("K9RS_SCALE_LOG") {
        let _ = std::fs::copy(&log, to);
    }
    term.send("\x03");
    term.wait_exit(Duration::from_secs(10));
    report
}
