//! Live-update scenarios: the UI must follow changes made to the fake cluster.
#![cfg(unix)]

use std::time::Duration;

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;
use serde_json::json;

#[test]
fn pod_created_in_the_cluster_appears_without_refresh() {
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
    // Deleting it removes the row again.
    s.api
        .store()
        .delete(&pods, Some("default"), "late-arrival")
        .expect("delete");
    s.term.expect_gone("late-arrival");
}

#[test]
fn churn_mode_adds_new_pods_to_the_table() {
    let opts = Options {
        churn: Some(Duration::from_millis(300)),
        ..Options::default()
    };
    let Some(s) = Session::start(opts, &[]) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.expect("churn-");
}

#[test]
fn restart_counter_updates_in_place() {
    let Some(s) = Session::start_ready() else {
        return;
    };
    s.term.expect("17"); // initial restart count of the crashloop fixture
    let pods = s.api.store().find("", "v1", "pods").expect("pods resource");
    s.api
        .store()
        .update(&pods, Some("default"), "crashloop", |p| {
            p["status"]["containerStatuses"][0]["restartCount"] = json!(99);
            Ok(())
        })
        .expect("update");
    s.term.expect("99");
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
    s.term.resize(k9rs_e2e::pty::ROWS, 220);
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
