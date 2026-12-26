//! Live data: the UI follows changes to the fake cluster, large lists, and the
//! views that show metrics.
#![cfg(unix)]

use std::time::Duration;

use crate::util::start;
use k9rs_e2e::pty::{ROWS, Session, WAIT};
use k9rs_fakeapi::Options;
use serde_json::json;

const ESC: &str = "\x1b";

#[test]
fn created_changed_and_deleted_pods_show_without_refresh() {
    let Some(s) = Session::start_ready() else {
        return;
    };
    let pods = s.api.store().find("", "v1", "pods").expect("pods resource");
    s.api
        .store()
        .create(
            &pods,
            Some("default"),
            json!({
                "metadata": {"name": "late-arrival"},
                "spec": {"nodeName": "k9rs-worker", "containers": [{"name": "c", "image": "busybox"}]},
            }),
        )
        .expect("create");
    s.term.expect("late-arrival");
    let restarts = |screen: &str, n: &str| {
        screen
            .lines()
            .any(|l| l.contains("crashloop") && l.split_whitespace().any(|w| w == n))
    };
    s.term
        .wait_until(WAIT, |sc| restarts(sc, "17"))
        .expect("the fixture's restart count");
    s.api
        .store()
        .update(&pods, Some("default"), "crashloop", |p| {
            p["status"]["containerStatuses"][0]["restartCount"] = json!(99);
            Ok(())
        })
        .expect("update");
    s.term
        .wait_until(WAIT, |sc| restarts(sc, "99"))
        .expect("the new restart count");
    s.api
        .store()
        .delete(&pods, Some("default"), "late-arrival")
        .expect("delete");
    s.term.expect_gone("late-arrival");
}

/// A list this large is drawn in two steps (first screen, then everything).
#[test]
fn a_large_list_shows_its_first_screen_and_then_every_row() {
    let opts = Options {
        pods: 6000,
        ..Options::default()
    };
    let Some(mut s) = Session::start(opts, &["-A"]) else {
        return;
    };
    // Wide enough that the pod names are not truncated.
    s.term.resize(ROWS, 220);
    s.term.expect("synthetic-00000");
    // Sorts last among the synthetic pods: not part of the first screen.
    s.term.send("/synthetic-05999");
    let row = |screen: &str| {
        screen
            .lines()
            .any(|l| l.contains("load-9") && l.contains("synthetic-05999"))
    };
    s.term
        .wait_until(Duration::from_mins(1), row)
        .expect("the last pod");
}

#[test]
fn pulses_capacity_and_sparklines_show_live_numbers() {
    let config = "k9rs:\n  metrics_interval_secs: 1\n  sparklines: true\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
        return;
    };
    s.term.expect("CPU-TREND");
    s.term.expect("█");

    s.term.send(":pu\r");
    s.term.expect("WARNING EVENTS");
    s.term.expect("ready ");
    let screen = s.term.expect("run ");
    assert!(!screen.contains("ready 0/0"), "{screen}");
    // Third tile: pods, on its running row. Enter opens those, Esc comes back,
    // Esc leaves.
    s.term.send("ll\r");
    s.term.expect("RESTARTS");
    s.term.expect("status.phase=Running");
    s.term.expect_gone("pending-pod");
    s.term.send(ESC);
    s.term.expect("WARNING EVENTS");
    s.term.expect("run ");
    s.term.send(ESC);
    s.term.expect_gone("WARNING EVENTS");

    s.term.send(":cap all\r");
    s.term.expect("Cluster totals");
    s.term
        .wait_until(WAIT, |sc| {
            sc.lines()
                .any(|l| l.contains("k9rs-worker") && l.contains('%'))
        })
        .expect("a node row with percentages");
    s.term.send("\t");
    s.term.expect("kube-system");
    s.term.send(ESC);
    s.term.expect_gone("Cluster totals");

    // Without `all`: the current namespace, until `0` shows all.
    s.term.send(":capacity\r");
    s.term.expect("pods of default only");
    s.term.send("\t");
    s.term.expect("Namespaces (tab: nodes)");
    s.term.expect_gone("kube-system");
    s.term.send("0");
    s.term.expect_gone("pods of default only");
    s.term.send("\t");
    s.term.expect("kube-system");
}
