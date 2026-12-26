//! k9s' keys between related objects, and the version warning, through the
//! real binary against the fake API.
#![cfg(unix)]

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

#[test]
fn o_shift_j_z_and_f_follow_a_row_to_its_relatives() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
    s.term.send("f");
    s.term.expect("no port-forward defined");
    s.term.send("o");
    s.term.expect("nodes");
    s.term.expect_gone("web-7d9f8b6");
    s.term.send("\x1b");
    s.term.expect("web-7d9f8b6");
    s.term.send("J"); // shift-j: the pod's replica set
    s.term.expect("replicasets");
    s.term.send("J"); // and its deployment
    s.term.expect("deployments");
    s.term.send("z");
    s.term.expect("replicasets");
    s.term.expect("web-7d9f8b6");
}

#[test]
fn a_cluster_outside_the_supported_range_is_named_in_the_status_line() {
    let opts = Options {
        minor: 29,
        ..Options::default()
    };
    let Some(s) = Session::start(opts, &[]) else {
        return;
    };
    s.term
        .expect("cluster 1.29 is older than the supported range");
}
