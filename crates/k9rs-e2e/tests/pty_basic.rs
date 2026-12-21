//! Drive the real `k9rs` binary in a pseudo-terminal against the in-process fake API.
//!
//! No cluster, no container runtime: runs in plain `cargo test` (Unix only). The binary is
//! built on demand, see `k9rs_e2e::pty`. Failures dump the terminal screen.
#![cfg(unix)]

use std::time::Duration;

use k9rs_e2e::pty::Session;

const EXIT_WAIT: Duration = Duration::from_secs(20);

#[test]
fn startup_shows_pods_table_with_fixture_rows() {
    let Some(s) = Session::start_ready() else {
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
    assert!(
        s.term.in_alt_screen(),
        "TUI should run in the alternate screen"
    );
}

#[test]
fn command_mode_switches_to_deployments() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    // The fixture Deployment `web` has 2/2 replicas ready.
    s.term.expect("2/2");
    s.term.expect_gone("crashloop");
}

#[test]
fn filter_narrows_pods_to_the_crashloop_pod() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.expect("pending-pod");
    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
    let screen = s.term.expect("crashloop");
    assert!(!screen.contains("db-0"), "{screen}");
}

#[test]
fn enter_on_a_pod_drills_into_its_containers() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
    s.term.send("\r");
    // Containers view: the container is called `fail`, with its image.
    let screen = s.term.expect("busybox:1.36");
    assert!(screen.contains("fail"), "{screen}");
}

#[test]
fn y_shows_the_yaml_manifest() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
    s.term.send("y");
    let screen = s.term.expect("apiVersion:");
    for want in ["metadata:", "name: crashloop", "namespace: default"] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
}

/// Known app bug: list/watch items carry no `kind` (the real API server omits it too), so the
/// YAML view built from the cache lacks the `kind:` line that `kubectl get -o yaml` shows.
#[test]
#[ignore = "known app bug: YAML view lacks `kind:`"]
fn yaml_includes_kind() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
    s.term.send("y");
    let screen = s.term.expect("apiVersion:");
    assert!(screen.contains("kind: Pod"), "{screen}");
}

#[test]
fn ctx_command_lists_the_fake_contexts() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":ctx\r");
    let screen = s.term.expect("k9rs-fake-system");
    assert!(screen.contains("k9rs-fake"), "{screen}");
}

#[test]
fn q_leaves_and_restores_the_terminal() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    // `q` first pops the pods view back to the home screen, the second one quits.
    s.term.send("q");
    s.term.expect("q quits");
    s.term.send("q");
    let code = s.term.wait_exit(EXIT_WAIT);
    assert_eq!(code, Some(0), "screen:\n{}", s.term.screen());
    assert!(!s.term.in_alt_screen(), "alternate screen not left");
    assert!(!s.term.cursor_hidden(), "cursor left hidden");
}

/// Known app bug: the screen under the first table (reached with `q` / Esc) has a static
/// "Connecting…" body although the header reports a live connection.
#[test]
#[ignore = "known app bug: home screen says Connecting… when already connected"]
fn home_screen_does_not_claim_to_be_connecting() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("q");
    let screen = s.term.expect("q quits");
    assert!(!screen.contains("Connecting"), "{screen}");
}
