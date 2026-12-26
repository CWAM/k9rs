//! PTY tests of tabs and split panes.
#![cfg(unix)]

use std::path::PathBuf;

use crate::util::{start, wait_until, write_config};
use k9rs_e2e::pty::Session;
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
fn tabs_keep_their_own_view_stay_current_and_follow_the_context() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/crash\r");
    s.term.expect_gone("done-x7k2p");
    s.term.send(NEW_TAB); // the same view again, with its filter
    s.term.expect(" 2 pods(default) /crash");
    s.term.send(":pods kube-system\r");
    s.term.expect("coredns-6f6");
    // Each tab has its own namespace, filter and history.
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
    s.term.send(":deploy default\r");
    s.term.expect("UP-TO-DATE");
    s.term.send(F1);
    s.term.expect("CrashLoopBackOff");
    s.term.send(F2);
    s.term.expect("UP-TO-DATE");
    s.term.expect_gone("CrashLoopBackOff");

    // A tab in the background is up to date when you come back.
    let store = s.api.store();
    let pods = store.find("", "v1", "pods").expect("pods");
    store
        .delete(&pods, Some("default"), "crashloop")
        .expect("delete");
    s.term.send("{");
    s.term.expect("pods(default) /crash");
    s.term.expect_gone("CrashLoopBackOff");
    s.term.send(CLOSE_TAB);
    s.term.expect("UP-TO-DATE");
    // One tab left: no tab bar.
    s.term.expect_gone(" 1 deployments(default)");

    // A context switch keeps the tabs, in the new context.
    s.term.send(":tab svc\r");
    s.term.expect("CLUSTER-IP");
    s.term.send(&format!(":ctx {CONTEXT_KUBE_SYSTEM}\r"));
    s.term.expect("NS: kube-system");
    s.term.expect(" 1 deployments(kube-system)");
    s.term.send("{");
    s.term.expect("coredns");
}

#[test]
fn split_panes_take_keys_where_the_focus_or_the_click_is() {
    let config = "k9s:\n  ui:\n    enableMouse: true\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
        return;
    };
    s.term.send(SPLIT_V);
    s.term.send(":deploy\r");
    // Both on screen.
    s.term.expect("UP-TO-DATE");
    s.term.expect("crashloop");
    // The header shows before the row does, and Enter needs the row.
    s.term.expect("deployments(default)[1]");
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
    s.term.expect("deployments(default)[1]");
    s.term.send("q"); // at the bottom of the stack: closes the pane
    s.term.expect_gone("UP-TO-DATE");
    s.term.expect("web-7d9f8b6");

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
fn saved_tabs_open_again_and_changes_are_saved() {
    let state = format!(
        "contexts:\n  k9rs-fake/{CONTEXT}:\n    active_tab: 1\n    tabs:\n\
         \x20   - focus: 0\n      panes:\n      - {{view: apps/v1/deployments, namespace: default}}\n\
         \x20   - split: stacked\n      focus: 1\n      panes:\n\
         \x20     - {{view: v1/services, namespace: default}}\n\
         \x20     - {{view: v1/pods, namespace: kube-system}}\n"
    );
    let mut file = PathBuf::new();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(home, "config.yaml", "k9rs:\n  restore_tabs: true\n");
        file = home.join("state/k9rs/state.yaml");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, &state).expect("state");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("CLUSTER-IP");
    s.term.expect("coredns-6f6");
    s.term.expect("NS: kube-system");
    s.term.expect(" 1 deployments(default)");
    s.term.send(F1);
    s.term.expect("UP-TO-DATE");
    s.term.send(":tab cm\r");
    wait_until("the new tab to be saved", || {
        std::fs::read_to_string(&file).is_ok_and(|t| t.contains("v1/configmaps"))
    });
}
