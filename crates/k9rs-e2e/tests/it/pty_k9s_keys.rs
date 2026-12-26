//! The k9s keys built last (sanitize, used by, namespace keys, context rename,
//! the log view's and the owner picker), through the real binary against the
//! fake API.
#![cfg(unix)]

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

/// The names of the pods the fake cluster has in `ns`.
fn pods(s: &Session, ns: &str) -> Vec<String> {
    let (_, list) = s.api.store().list("", "pods", Some(ns));
    list.iter()
        .filter_map(|p| p["metadata"]["name"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn z_sanitizes_after_the_typed_confirmation_only() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("z");
    let screen = s.term.expect("delete 3");
    for named in [
        "default/crashloop",
        "default/done-x7k2p",
        "default/pending-pod",
    ] {
        assert!(screen.contains(named), "{screen}");
    }
    s.term.send("\x1b");
    s.term.expect_gone("Sanitize");
    assert!(pods(&s, "default").contains(&"crashloop".to_owned()));

    s.term.send("z");
    s.term.expect("delete 3");
    s.term.send("delete 3\r");
    s.term.expect("sanitized 3/3 pods");
    let left = pods(&s, "default");
    assert!(left.contains(&"db-0".to_owned()), "{left:?}");
    assert!(
        left.iter()
            .all(|p| !p.starts_with("done") && p != "crashloop")
    );
    s.term.send("z");
    s.term.expect("no completed or failed pods");
}

#[test]
fn z_is_refused_in_read_only_mode() {
    let Some(mut s) = Session::start(Options::default(), &["--readonly"]) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send("z");
    s.term.expect("read-only mode: Sanitize is disabled");
    assert_eq!(pods(&s, "default").len(), 6);
}
