//! PTY tests of navigation and multi-scope views: history, the command
//! palette, several namespaces, mixed kinds, saved filters and hiding
//! completed pods.
#![cfg(unix)]

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

#[test]
fn brackets_go_back_and_forward_after_drilling() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.expect("2/2");
    s.term.send("\r"); // drill into web's pods
    s.term.expect("web-7d9f8b6");
    s.term.expect_gone("UP-TO-DATE");
    s.term.send("[");
    s.term.expect("UP-TO-DATE");
    s.term.send("]");
    s.term.expect("web-7d9f8b6");
    s.term.expect_gone("UP-TO-DATE");
    s.term.send("[[");
    s.term.expect("crashloop");
    // The history view lists what was visited; Enter jumps.
    s.term.send(":history\r");
    s.term.expect("SELECTED");
    s.term.expect("deployments(default)");
}

#[test]
fn the_palette_finds_deploy_by_typing_dpl() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("\x10"); // ctrl-p
    s.term.expect("Command palette");
    s.term.send("dpl");
    s.term.expect("deployments  (deploy)");
    s.term.send("\r");
    s.term.expect("UP-TO-DATE");
}

#[test]
fn a_palette_action_presses_its_key() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("\x10");
    s.term.expect("Command palette");
    s.term.send("hide comp");
    s.term.expect("<shift-h>");
    s.term.send("\r");
    s.term.expect("[completed hidden]");
    s.term.expect_gone("done-x7k2p");
}

#[test]
fn several_namespaces_share_one_table() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pods default,kube-system\r");
    s.term.expect("coredns-6f6");
    s.term.expect("crashloop");
    s.term.expect("NAMESPACE");
    s.term.send(":ns default,kube-system\r");
    s.term.expect("NS: default,kube-system");
}

#[test]
fn the_namespace_flag_takes_a_list() {
    let Some(s) = Session::start(Options::default(), &["-n", "default,kube-system"]) else {
        return;
    };
    s.term.expect("NS: default,kube-system");
    s.term.expect("etcd-k9rs");
    s.term.expect("crashloop");
}

#[test]
fn marked_namespaces_are_listed_together() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":ns\r");
    s.term.expect("kube-system");
    s.term.expect("demo");
    // Rows are sorted by name: default, demo, kube-…
    s.term.send(" j j \r");
    s.term.expect("NS: default,demo,kube-");
}

#[test]
fn mixed_kinds_share_one_table_and_drill_by_kind() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pods,svc\r");
    s.term.expect("KIND");
    s.term.expect("Service");
    s.term.expect("crashloop");
    s.term.send(":workloads\r");
    s.term.expect("Deployment");
    s.term.expect_gone("crashloop");
    s.term.expect("2/2");
    // Rows of several kinds arrive in any order, so pin the cursor on the
    // web deployment with a filter before drilling.
    s.term.send("/web\r");
    s.term.expect_gone("done");
    s.term.send("\r"); // the web deployment drills into its pods
    s.term.expect("web-7d9f8b6");
}

#[test]
fn shift_h_toggles_completed_pods() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.expect("done-x7k2p");
    s.term.send("H");
    s.term.expect_gone("done-x7k2p");
    s.term.expect("[completed hidden]");
    s.term.send("H");
    s.term.expect("done-x7k2p");
}

#[test]
fn saved_filters_are_recalled_and_defaults_applied() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("config.yaml"),
            "k9rs:\n  default_filters: {deployments: nothing-matches}\n",
        )
        .expect("config");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send("/crash\x13"); // ctrl-s saves
    s.term.expect("saved filter");
    s.term.send("\x1b");
    s.term.expect("pending-pod");
    s.term.send(":pods\r");
    s.term.expect("pods(default)   pods(default)");
    s.term.send("/\x1b[A"); // Up recalls it
    s.term.expect_gone("pending-pod");
    s.term.send("\r");
    s.term.send("\x1b");
    s.term.expect("pending-pod");
    s.term.send(":deploy\r");
    s.term.expect("/nothing-matches (default)");
    s.term.send("\x1b");
    s.term.expect_gone("nothing-matches");
    s.term.expect("web");
}

#[test]
fn history_returns_to_yaml_describe_and_logs() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/crashloop\r");
    s.term.expect_gone("done-x7k2p");
    s.term.send("y");
    s.term.expect("apiVersion");
    s.term.send("\x1b");
    s.term.expect_gone("apiVersion");
    // Esc stepped back, so forward opens the YAML again.
    s.term.send("]");
    s.term.expect("apiVersion");
    s.term.send("[");
    s.term.expect_gone("apiVersion");
    s.term.send("d");
    s.term.expect("Containers:");
    s.term.send("\x1b");
    s.term.expect_gone("Containers:");
    s.term.send("l");
    s.term.expect("crashloop/fail");
    s.term.send("\x1b");
    s.term.expect_gone("crashloop/fail");
    s.term.send(":history\r");
    s.term.expect("SELECTED");
    s.term.expect("logs(default/crashloop");
    s.term.send("\x1b");
    s.term.expect_gone("SELECTED");
    s.term.send("]");
    s.term.expect("crashloop/fail");
}

#[test]
fn hidden_completed_pods_stay_hidden_in_the_next_view_and_run() {
    let mut home = std::path::PathBuf::new();
    let Some(mut s) = Session::start_with(Options::default(), &[], |h| {
        h.clone_into(&mut home);
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("done-x7k2p");
    s.term.send("H");
    s.term.expect_gone("done-x7k2p");
    let state = home.join("state/k9rs/state.yaml");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !std::fs::read_to_string(&state).is_ok_and(|t| t.contains("hide_completed")) {
        assert!(std::time::Instant::now() < deadline, "not saved");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    s.term.send(":svc\r");
    s.term.expect("CLUSTER-IP");
    s.term.send(":pods\r");
    s.term.expect("[completed hidden]");
    s.term.expect("crashloop");
    s.term.expect_gone("done-x7k2p");
}

#[test]
fn a_skin_rule_dresses_the_context_and_titles_count_rows() {
    let Some(s) = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(dir.join("skins")).expect("mkdir");
        std::fs::write(
            dir.join("config.yaml"),
            "k9rs:\n  skins:\n  - {match: '^k9rs-', skin: blue}\n",
        )
        .expect("config");
        std::fs::write(
            dir.join("skins/blue.yaml"),
            "k9s:\n  body:\n    bgColor: navy\n",
        )
        .expect("skin");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.expect("pods(default)[");
    // Palette entry 4 is `navy`.
    assert_eq!(s.term.background(20, 100), Some(vt100::Color::Idx(4)));
}

#[test]
fn the_column_picker_hides_a_column_for_the_kind() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.expect("READY");
    s.term.send("\x0f");
    s.term.expect("[x] NAME");
    // NAME is first; move down to READY and hide it.
    s.term.send("jj ");
    s.term.expect("[ ] READY");
    s.term.send("\r");
    s.term.expect_gone("Columns");
    s.term.expect_gone("READY");
    // A new table of the same kind, in another view, keeps the choice.
    s.term.send(":svc\r");
    s.term.expect("services(");
    s.term.send(":pods\r");
    s.term.expect("STATUS");
    s.term.expect_gone("READY");
    // `r` goes back to the default columns.
    s.term.send("\x0f");
    s.term.expect("[ ] READY");
    s.term.send("r");
    s.term.expect("READY");
}

#[test]
fn pinned_contexts_switch_on_alt_digits() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pin\r");
    s.term.expect("to alt-1");
    s.term.send(":pin k9rs-fake-system\r");
    s.term.expect("pinned k9rs-fake-system to alt-2");
    s.term.send(":ctx\r");
    s.term.expect("PIN");
    s.term.expect("alt-2");
    s.term.send("\x1b2");
    s.term.expect_gone("contexts");
    s.term.expect("coredns");
    s.term.send("\x1b1");
    s.term.expect("crashloop");
    s.term.send("\x1b3");
    s.term.expect("no context pinned to alt-3");
}
