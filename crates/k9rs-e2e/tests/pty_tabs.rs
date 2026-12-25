//! PTY tests of tabs and split panes.
#![cfg(unix)]

use k9rs_e2e::pty::Session;

const CTRL_T: &str = "\x14";
const CTRL_Q: &str = "\x11";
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
    s.term.send(CTRL_Q);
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
    s.term.send(CTRL_T); // the same view again, with its filter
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
