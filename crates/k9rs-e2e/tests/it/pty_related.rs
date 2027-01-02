//! k9s' keys between related objects, and what the status line says on
//! connecting, through the real binary against the fake API.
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
    // Each title counts its one row, which is there to act on by then.
    s.term.send("J"); // shift-j: the pod's replica set
    s.term.expect("metadata.name=web-7d9f8b6c5[1]");
    s.term.send("J"); // and its deployment
    s.term.expect("metadata.name=web[1]");
    s.term.send("z");
    s.term.expect("replicasets(default)[1]");
    s.term.expect("web-7d9f8b6c5");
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

#[test]
fn tls_workarounds_are_named_in_the_status_line() {
    // From the command line, and from the context's file (ADR-0016).
    let Some(s) = Session::start_with(Options::default(), &["--no-tls-resumption"], |home| {
        let file = home.join("config/k9rs/clusters/k9rs-fake/k9rs-fake/config.yaml");
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, "k9rs:\n  tls:\n    trust_exact_server_cert: true\n").expect("write");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect(
        "TLS workarounds: no TLS session resumption, server certificate may be the exact CA",
    );
    s.term.expect("crashloop");
}
