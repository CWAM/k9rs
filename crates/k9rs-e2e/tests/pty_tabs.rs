//! PTY tests of tabs and split panes.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::{CONTEXT, CONTEXT_KUBE_SYSTEM, Options};

const NEW_TAB: &str = "\x1bt";
const CLOSE_TAB: &str = "\x1bw";
const SPLIT_V: &str = "\x1bv";
const SPLIT_H: &str = "\x1bh";
const FOCUS: &str = "\x1bo";
const CLOSE_PANE: &str = "\x1bq";
const F1: &str = "\x1bOP";
const F2: &str = "\x1bOQ";

#[test]
fn a_second_tab_opens_switches_and_closes() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":tab deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.expect(" 1 pods(default)");
    s.term.expect(" 2 deployments(default)");
    s.term.expect_gone("crashloop");
    s.term.send("{");
    s.term.expect("crashloop");
    s.term.expect_gone("UP-TO-DATE");
    s.term.send("}");
    s.term.expect("UP-TO-DATE");
    s.term.send(F1);
    s.term.expect("crashloop");
    s.term.send(F2);
    s.term.expect("UP-TO-DATE");
    s.term.send(CLOSE_TAB);
    s.term.expect("crashloop");
    // One tab left: no tab bar.
    s.term.expect_gone(" 1 pods(default)");
}

#[test]
fn each_tab_keeps_its_namespace_filter_and_history() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/crash\r");
    s.term.expect_gone("done-x7k2p");
    s.term.send(NEW_TAB); // the same view again, with its filter
    s.term.expect(" 2 pods(default) /crash");
    s.term.send(":pods kube-system\r");
    s.term.expect("coredns-6f6");
    s.term.send("[");
    s.term.expect("crashloop");
    s.term.send("]");
    s.term.expect("coredns-6f6");
    s.term.send("{");
    s.term.expect("crashloop");
    s.term.expect("NS: default");
    s.term.expect_gone("done-x7k2p");
    s.term.send("}");
    s.term.expect("coredns-6f6");
}

#[test]
fn a_background_tab_is_up_to_date_when_you_come_back() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":tab svc\r");
    s.term.expect("CLUSTER-IP");
    s.term.expect_gone("crashloop");
    // Change the cluster while the pods are in the background.
    let store = s.api.store();
    let pods = store.find("", "v1", "pods").expect("pods");
    store
        .delete(&pods, Some("default"), "crashloop")
        .expect("delete");
    s.term.send("{");
    s.term.expect("done-x7k2p");
    s.term.expect_gone("crashloop");
}

#[test]
fn split_panes_take_keys_where_the_focus_is() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(SPLIT_V);
    s.term.send(":deploy\r");
    // Both on screen.
    s.term.expect("UP-TO-DATE");
    s.term.expect("crashloop");
    s.term.send("\r"); // drills in the right pane only
    s.term.expect_gone("UP-TO-DATE");
    s.term.send(FOCUS);
    s.term.send(":svc\r");
    s.term.expect("CLUSTER-IP");
    s.term.expect("web-7d9f8b6");
    s.term.send(CLOSE_PANE);
    s.term.expect_gone("CLUSTER-IP");
    s.term.send(SPLIT_H);
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("q"); // at the bottom of the stack: closes the pane
    s.term.expect_gone("UP-TO-DATE");
    s.term.expect("web-7d9f8b6");
}

#[test]
fn a_context_switch_keeps_the_tabs_in_the_new_context() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":tab deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send(&format!(":ctx {CONTEXT_KUBE_SYSTEM}\r"));
    s.term.expect("NS: kube-system");
    s.term.expect(" 1 pods(kube-system)");
    s.term.send("{");
    s.term.expect("coredns-6f6");
}

#[test]
fn a_click_focuses_the_pane_it_lands_in() {
    let Some(mut s) = session_with("k9s:\n  ui:\n    enableMouse: true\n", "") else {
        return;
    };
    s.term.send(SPLIT_V);
    s.term.send(":svc\r");
    s.term.expect("CLUSTER-IP");
    // SGR left press and release in the left half, on a row of the table.
    s.term.send("\x1b[<0;10;12M\x1b[<0;10;12m");
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    // The left pane changed; the right one still lists services.
    s.term.expect("CLUSTER-IP");
}

#[test]
fn saved_tabs_open_again() {
    let state = format!(
        "contexts:\n  k9rs-fake/{CONTEXT}:\n    active_tab: 1\n    tabs:\n\
         \x20   - focus: 0\n      panes:\n      - {{view: apps/v1/deployments, namespace: default}}\n\
         \x20   - split: stacked\n      focus: 1\n      panes:\n\
         \x20     - {{view: v1/services, namespace: default}}\n\
         \x20     - {{view: v1/pods, namespace: kube-system}}\n"
    );
    let Some(mut s) = session_with("k9rs:\n  restore_tabs: true\n", &state) else {
        return;
    };
    s.term.expect("CLUSTER-IP");
    s.term.expect("coredns-6f6");
    s.term.expect("NS: kube-system");
    s.term.expect(" 1 deployments(default)");
    s.term.send(F1);
    s.term.expect("UP-TO-DATE");
}

#[test]
fn tabs_are_remembered_when_asked_to() {
    let dir = Arc::new(Mutex::new(PathBuf::new()));
    let home = dir.clone();
    let Some(mut s) = Session::start_with(Options::default(), &[], move |h| {
        *home.lock().expect("lock") = h.to_owned();
        write(
            h,
            "config/k9rs/config.yaml",
            "k9rs:\n  restore_tabs: true\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":tab svc\r");
    s.term.expect("CLUSTER-IP");
    let file = dir.lock().expect("lock").join("state/k9rs/state.yaml");
    let saved = || std::fs::read_to_string(&file).unwrap_or_default();
    let deadline = Instant::now() + WAIT;
    while !(saved().contains("v1/services") && saved().contains("v1/pods")) {
        assert!(Instant::now() < deadline, "not saved: {}", saved());
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn write(home: &Path, file: &str, text: &str) {
    let path = home.join(file);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(path, text).expect("write");
}

fn session_with(config: &'static str, state: &str) -> Option<Session> {
    let state = state.to_owned();
    let s = Session::start_with(Options::default(), &[], move |home| {
        write(home, "config/k9rs/config.yaml", config);
        if !state.is_empty() {
            write(home, "state/k9rs/state.yaml", &state);
        }
        Vec::new()
    })?;
    if !config.contains("restore_tabs") {
        s.term.expect("crashloop");
    }
    Some(s)
}
