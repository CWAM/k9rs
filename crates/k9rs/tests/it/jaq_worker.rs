//! `jaq` log filters run in a child of the k9rs binary, which can be killed.

use std::path::Path;
use std::time::{Duration, Instant};

use k9rs_tui::log_jaq::Worker;

const PROGRAM: &str = env!("CARGO_BIN_EXE_k9rs");
const PATIENCE: Duration = Duration::from_secs(30);

fn child(expr: &str) -> Worker {
    Worker::start_in(Some(Path::new(PROGRAM)), expr, None).expect("starts")
}

#[test]
fn a_child_evaluates_lines_in_order_and_refusals_start_none() {
    let worker = child("select(.a > 1) | .a");
    for (id, line) in [r#"{"a":1}"#, r#"{"a":2}"#, "not json"].iter().enumerate() {
        assert!(worker.submit(id, (*line).to_owned()));
    }
    let outputs: Vec<_> = (0..3)
        .map(|_| worker.result(PATIENCE).expect("a result"))
        .map(|r| (r.id, r.output))
        .collect();
    assert_eq!(outputs[0], (0, None));
    assert_eq!(outputs[1], (1, Some("2".to_owned())));
    assert!(outputs[2].1.as_ref().is_some_and(|o| o.contains("error")));
    let refused = Worker::start_in(Some(Path::new(PROGRAM)), "[range(9)]", None);
    assert!(refused.is_err_and(|e| e.contains("range")));
}

#[cfg(target_os = "linux")]
#[test]
fn dropping_a_worker_stops_an_evaluation_that_would_run_for_hours() {
    let worker = child(".a as $a | [$a[] as $x | $a[] as $y | $a[] as $z | 1] | length");
    let pid = worker.process_id().expect("a child");
    let items = vec!["1"; 5000].join(",");
    assert!(worker.submit(0, format!(r#"{{"a":[{items}]}}"#)));
    assert!(worker.result(Duration::from_millis(500)).is_none());
    let process = Path::new("/proc").join(pid.to_string());
    assert!(process.exists());
    let started = Instant::now();
    drop(worker);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!process.exists(), "the worker is still there");
}

/// `cargo test --release -p k9rs --test it jaq_worker:: -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, for docs/performance.md"]
fn throughput_of_a_child_against_a_thread() {
    const LINES: usize = 100_000;
    let line = r#"{"ts":"2026-01-01T00:00:00Z","level":"error","msg":"request failed","status":503,"path":"/api/v1/things"}"#;
    for (name, program) in [("thread", None), ("process", Some(Path::new(PROGRAM)))] {
        for _ in 0..3 {
            let started = Instant::now();
            let worker = Worker::start_in(program, r#"select(.level == "error") | .msg"#, None)
                .expect("starts");
            assert!(worker.submit(0, line.to_owned()));
            worker.result(PATIENCE).expect("first");
            let first = started.elapsed();
            let started = Instant::now();
            for id in 0..LINES {
                assert!(worker.submit(id, line.to_owned()));
            }
            for _ in 0..LINES {
                worker.result(PATIENCE).expect("a result");
            }
            let took = started.elapsed();
            println!("{name}: first line {first:?}, {LINES} lines {took:?}");
        }
    }
}
