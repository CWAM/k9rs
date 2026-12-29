//! Drive the real `k9rs` binary in a pseudo-terminal against the in-process fake API.
//!
//! No cluster, no container runtime: runs in plain `cargo test` (Unix only). The binary is
//! built on demand, see `k9rs_e2e::pty`. Failures dump the terminal screen.
//!
//! Here: startup, commands, history, namespaces and filters.
#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use crate::util::{start, wait_until};
use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

const EXIT_WAIT: Duration = Duration::from_secs(20);
const ESC: &str = "\x1b";

#[test]
fn pods_open_as_yaml_and_containers_and_q_restores_the_terminal() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let screen = s.term.expect("CrashLoopBackOff");
    for want in [
        "Context: k9rs-fake",
        "NS: default",
        "NAME",
        "READY",
        "STATUS",
        "web-7d9f8b6",
        "pending-pod",
        "done-x7k2p",
        "Completed",
        "db-0",
    ] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
    assert!(s.term.in_alt_screen(), "not in the alternate screen");
    // Regression: the first table is the root view, so Esc must not reveal a
    // "Connecting…" placeholder underneath it. Nothing is drawn to wait for.
    s.term.send(ESC);
    std::thread::sleep(Duration::from_millis(500));
    let screen = s.term.screen();
    assert!(!screen.contains("Connecting"), "{screen}");

    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
    s.term.send("y");
    // List items carry no `kind`; k9rs adds it from discovery.
    let screen = s.term.expect("apiVersion:");
    for want in [
        "kind: Pod",
        "metadata:",
        "name: crashloop",
        "namespace: default",
    ] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
    s.term.send(ESC);
    s.term.expect_gone("apiVersion:");
    s.term.send("\r");
    let screen = s.term.expect("busybox:1.36");
    assert!(screen.contains("fail"), "{screen}");
    s.term.send(ESC);
    s.term.expect_gone("busybox:1.36");
    s.term.send(ESC); // clears the filter
    s.term.expect("pending-pod");

    // One `q` quits from the root view.
    s.term.send("q");
    let code = s.term.wait_exit(EXIT_WAIT);
    assert_eq!(code, Some(0), "screen:\n{}", s.term.screen());
    assert!(!s.term.in_alt_screen(), "alternate screen not left");
    assert!(!s.term.cursor_hidden(), "cursor left hidden");
}

/// No plugin, shell or editor has run: the handlers are there from the start.
#[cfg(unix)]
#[test]
fn sigterm_right_after_start_up_restores_the_terminal() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let pid = s.term.pid().expect("pid").to_string();
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("kill");
    assert!(killed.success());
    assert_eq!(s.term.wait_exit(EXIT_WAIT), Some(128 + 15));
    assert!(!s.term.in_alt_screen(), "alternate screen not left");
}

#[test]
fn the_palette_and_tab_completion_run_commands_and_keys() {
    let mut home = PathBuf::new();
    let Some(mut s) = Session::start_with(Options::default(), &[], |h| {
        h.clone_into(&mut home);
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("done-x7k2p");
    // The palette finds a resource by scattered letters.
    s.term.send("\x10"); // ctrl-p
    s.term.expect("Command palette");
    s.term.send("dpl");
    s.term.expect("deployments  (deploy)");
    s.term.send("\r");
    s.term.expect("UP-TO-DATE");
    s.term.send(":pods\r");
    s.term.expect("done-x7k2p");
    s.term.send("\x10"); // ctrl-p
    s.term.expect("Command palette");
    s.term.send("pulses");
    s.term.expect("live cluster health tiles");
    s.term.send(ESC);
    s.term.expect_gone("live cluster health tiles");
    // A command that needs arguments is typed into the prompt.
    s.term.send("\x10");
    s.term.expect("Command palette");
    s.term.send("apply");
    s.term.expect("server-side apply a manifest");
    s.term.send("\r");
    s.term.expect_gone("server-side apply a manifest");
    s.term.expect(":apply");
    s.term.send(ESC);
    s.term.expect_gone(":apply");

    // An action presses its key.
    s.term.send("\x10");
    s.term.expect("Command palette");
    s.term.send("hide comp");
    s.term.expect("<shift-h>");
    s.term.send("\r");
    s.term.expect("[completed hidden]");
    s.term.expect_gone("done-x7k2p");
    s.term.send("H");
    s.term.expect("done-x7k2p");
    s.term.send("H");
    s.term.expect_gone("done-x7k2p");
    // The choice is saved, and holds in the next view of pods.
    let state = home.join("state/k9rs/state.yaml");
    wait_until("the choice to be saved", || {
        std::fs::read_to_string(&state).is_ok_and(|t| t.contains("hide_completed"))
    });
    s.term.send(":svc\r");
    s.term.expect("CLUSTER-IP");
    s.term.send(":pods\r");
    s.term.expect("[completed hidden]");
    s.term.expect("crashloop");
    s.term.expect_gone("done-x7k2p");
    // Tab completes a command.
    s.term.send(":appl\t");
    s.term.expect(":apply");
}

#[test]
fn history_steps_back_and_forward_through_every_kind_of_view() {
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
    s.term.expect_gone("UP-TO-DATE");
    s.term.send("[[");
    s.term.expect("crashloop");
    // The history view lists what was visited.
    s.term.send(":history\r");
    s.term.expect("SELECTED");
    s.term.expect("deployments(default)");
    s.term.send(ESC);
    s.term.expect_gone("SELECTED");

    s.term.send("/crashloop\r");
    s.term.expect_gone("done-x7k2p");
    s.term.send("y");
    s.term.expect("apiVersion");
    s.term.send(ESC);
    s.term.expect_gone("apiVersion");
    // Esc stepped back, so forward opens the YAML again.
    s.term.send("]");
    s.term.expect("apiVersion");
    s.term.send("[");
    s.term.expect_gone("apiVersion");
    s.term.send("d");
    s.term.expect("Containers:");
    s.term.send(ESC);
    s.term.expect_gone("Containers:");
    s.term.send("l");
    s.term.expect("crashloop/fail");
    s.term.send(ESC);
    s.term.expect_gone("crashloop/fail");
    s.term.send(":history\r");
    s.term.expect("SELECTED");
    s.term.expect("logs(default/crashloop");
    s.term.send(ESC);
    s.term.expect_gone("SELECTED");
    s.term.send("]");
    s.term.expect("crashloop/fail");

    // Helm pages and logs picked by a pattern come back too.
    s.term.send(":helm\r");
    s.term.expect("broken-chart-1.1.0");
    s.term.send("jv");
    s.term.expect("# user values");
    s.term.send("[");
    s.term.expect_gone("# user values");
    s.term.expect("broken-chart");
    s.term.send("]");
    s.term.expect("# user values");
    s.term.send("[");
    s.term.expect_gone("# user values");
    s.term.send(":logs /fghij\r");
    s.term.expect("web-7d9f8b6c5-fghij/sidecar");
    s.term.send("[");
    s.term.expect_gone("fghij/sidecar");
    s.term.send("]");
    s.term.expect("web-7d9f8b6c5-fghij/sidecar");
}

#[test]
fn namespaces_are_picked_by_number_command_mark_and_flag() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.expect("<0> all <1> default");
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("0");
    s.term.expect("coredns");
    s.term.expect("NS: all");
    s.term.send("1");
    s.term.expect_gone("coredns");
    s.term.expect("NS: default");
    // A new namespace becomes favourite number 1.
    s.term.send(":ns kube-system\r");
    s.term.expect("<1> kube-system <2> default");
    s.term.expect("coredns");
    s.term.send("2");
    s.term.expect("┌ deployments(default)[1]");
    s.term.expect_gone("coredns");
    // The table replaced itself: Esc goes back to the pods underneath.
    s.term.send(ESC);
    s.term.expect("┌ pods(default)");
    s.term.expect("crashloop");

    // Several namespaces share one table.
    s.term.send(":pods default,kube-system\r");
    s.term.expect("coredns-6f6");
    s.term.expect("crashloop");
    s.term.expect("NAMESPACE");
    s.term.send(":ns default\r");
    s.term.expect("NS: default ");
    s.term.send(":ns\r");
    s.term.expect("kube-system");
    s.term.expect("demo");
    // Rows are sorted by name: default, demo, kube-…
    s.term.send(" j j \r");
    s.term.expect("NS: default,demo,kube-");

    // `-n` takes a list, and `:xray` keeps to it.
    let Some(mut s) = Session::start(Options::default(), &["-n", "demo,kube-system"]) else {
        return;
    };
    s.term.expect("NS: demo,kube-system");
    s.term.expect("etcd-k9rs");
    s.term.send(":xray deploy\r");
    s.term.expect("coredns");
    let screen = s.term.screen();
    assert!(!screen.contains("web-7d9f8b6"), "{screen}");
}

#[test]
fn filters_are_saved_recalled_defaulted_and_checked() {
    let config = "k9rs:\n  default_filters: {deployments: nothing-matches}\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
        return;
    };
    s.term.send("/crash\x13"); // ctrl-s saves
    s.term.expect("saved filter");
    s.term.send(ESC);
    s.term.expect("pending-pod");
    s.term.send(":pods\r");
    s.term.expect("pods(default)   pods(default)");
    s.term.send("/\x1b[A"); // Up recalls it
    s.term.expect_gone("pending-pod");
    s.term.send("\r");
    s.term.send(ESC);
    s.term.expect("pending-pod");
    s.term.send(":deploy\r");
    s.term.expect("/nothing-matches (default)");
    s.term.send(ESC);
    s.term.expect_gone("nothing-matches");
    s.term.expect("web");

    // A filter error disappears once the filter parses.
    s.term.send(":pods\r");
    s.term.expect("crashloop");
    s.term.send("/-l\r");
    s.term.expect("expected a label selector");
    s.term.send("/-l app=web\r");
    s.term.expect_gone("expected a label selector");
    s.term.expect_gone("crashloop");
}

#[test]
fn a_flash_that_has_vanished_is_still_in_the_recent_messages() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":nosuchthing\r");
    s.term.expect("unknown resource");
    // The flash goes away on its own; the history must keep it.
    s.term.expect_gone("unknown resource");
    let recent = s.term.recent_lines();
    assert!(
        recent
            .iter()
            .any(|(_, text)| text.contains("unknown resource \"nosuchthing\"")),
        "flash missing from recent messages: {recent:?}"
    );
}
