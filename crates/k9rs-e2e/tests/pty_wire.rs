//! PTY tests of the views wired to the live cluster: workload logs, JSON logs,
//! the log pipe, `:pulses` and `:capacity`.
#![cfg(unix)]

use std::path::Path;

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;
use serde_json::json;

/// Refresh metrics every second.
fn fast_metrics(home: &Path) -> Vec<(String, String)> {
    let dir = home.join("config/k9rs");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("config.yaml"),
        "k9rs:\n  metrics_interval_secs: 1\n",
    )
    .expect("write config");
    Vec::new()
}

/// Open the logs of the JSON-logging pod.
fn json_logs() -> Option<Session> {
    let mut s = Session::start_ready()?;
    s.term.send(":pods demo\r");
    s.term.expect("json-logger");
    s.term.send("l");
    s.term.expect("logs demo/json-logger");
    s.term.expect("upstream reset");
    Some(s)
}

#[test]
fn logs_of_a_deployment_include_a_pod_created_later() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect_gone("crashloop");
    s.term.expect("2/2");
    s.term.send("/web\r");
    s.term.expect("deployments(default) /web");
    s.term.send("l");
    s.term.expect("logs default/web");
    s.term.expect("web-7d9f8b6c5-abcde/nginx");
    let pods = s.api.store().find("", "v1", "pods").expect("pods resource");
    s.api
        .store()
        .create(
            &pods,
            Some("default"),
            json!({
                "metadata": {"name": "web-late", "labels": {"app": "web"}},
                "spec": {"nodeName": "k9rs-worker", "containers": [{"name": "nginx", "image": "nginx"}]},
            }),
        )
        .expect("create");
    s.term.expect("web-late/nginx");
}

#[test]
fn j_toggles_pretty_json_and_l_filters_to_errors() {
    let Some(mut s) = json_logs() else { return };
    let pretty = s.term.screen();
    assert!(!pretty.contains("\"msg\""), "not pretty:\n{pretty}");
    s.term.send("J");
    s.term.expect("\"msg\":\"request handled\"");
    s.term.send("J");
    s.term.expect_gone("\"msg\"");
    // all -> warn+ -> error+
    s.term.send("L");
    s.term.expect_gone("request handled");
    s.term.expect("slow request");
    s.term.send("L");
    s.term.expect_gone("slow request");
    s.term.expect("upstream reset");
}

#[test]
fn json_pretty_default_comes_from_the_config() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("config.yaml"),
            "k9rs:\n  logs:\n    json_pretty: false\n",
        )
        .expect("write config");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":pods demo\r");
    s.term.expect("json-logger");
    s.term.send("l");
    s.term.expect("\"msg\":\"upstream reset\"");
}

#[test]
fn pipe_shows_the_output_of_the_command_on_the_shown_lines() {
    let Some(mut s) = json_logs() else { return };
    s.term.send("|");
    s.term.expect("Pipe log lines to command");
    s.term.send("grep -c upstream\r");
    s.term.expect("pipe grep -c upstream");
    s.term.send("\x1b");
    s.term.expect_gone("pipe grep");
    s.term.send("|");
    s.term.expect("Pipe log lines to command");
    // Up recalls the command; replace it by one whose output is lines.
    s.term.send("\x1b[A");
    s.term.expect("grep -c upstream");
    for _ in 0.."-c upstream".len() {
        s.term.send("\x7f");
    }
    s.term.send("slow\r");
    s.term.expect("pipe grep slow");
    s.term.expect("\"msg\":\"slow request\"");
    // Not a single look at the screen: the frame may still be half drawn.
    s.term.expect_gone("request handled");
}

#[test]
fn pipe_outside_a_log_view_says_so() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pipe\r");
    s.term.expect("pipe works in a log view");
}

#[test]
fn pulses_shows_live_numbers_and_opens_lists() {
    let Some(mut s) = Session::start_with(Options::default(), &[], fast_metrics) else {
        return;
    };
    s.term.expect("crashloop");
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
    s.term.send("\x1b");
    s.term.expect("WARNING EVENTS");
    s.term.send("\x1b");
    s.term.expect_gone("WARNING EVENTS");
}

#[test]
fn capacity_shows_node_rows_with_percentages() {
    let Some(mut s) = Session::start_with(Options::default(), &[], fast_metrics) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":cap all\r");
    s.term.expect("Cluster totals");
    let screen = s.term.expect("k9rs-worker");
    let row = screen
        .lines()
        .find(|l| l.contains("k9rs-worker") && l.contains('%'));
    assert!(row.is_some(), "{screen}");
    s.term.send("\t");
    s.term.expect("kube-system");
    s.term.send("\x1b");
    s.term.expect_gone("Cluster totals");
}

#[test]
fn capacity_keeps_to_the_current_namespace_until_0_shows_all() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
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

#[test]
fn pod_tables_draw_cpu_sparklines_when_asked() {
    let Some(s) = Session::start_with(Options::default(), &[], |home| {
        let env = fast_metrics(home);
        let path = home.join("config/k9rs/config.yaml");
        std::fs::write(
            path,
            "k9rs:\n  metrics_interval_secs: 1\n  sparklines: true\n",
        )
        .expect("write config");
        env
    }) else {
        return;
    };
    s.term.expect("CPU-TREND");
    s.term.expect("█");
}
