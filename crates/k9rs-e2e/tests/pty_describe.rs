//! PTY tests of what `describe` reads besides the object.
#![cfg(unix)]

use k9rs_e2e::pty::Session;

const ESC: &str = "\x1b";

/// Esc out of the description, and wait: a key sent right behind Esc would
/// read as alt-key.
fn back(s: &mut Session) {
    s.term.send(ESC);
    s.term.expect_gone("describe default");
}

/// Open `command`'s table, filter it to `row` and describe that row.
fn describe(s: &mut Session, command: &str, title: &str, row: &str) {
    s.term.send(&format!(":{command}\r"));
    s.term.expect(&format!("┌ {title}"));
    s.term.expect(row);
    s.term.send(&format!("/{row}\r"));
    // Let the filter settle before acting on the cursor row. The frame title
    // counts the rows: `nodes[2] /k9rs-worker`.
    s.term.expect(&format!("] /{row} "));
    s.term.send("d");
}

#[test]
fn describe_shows_related_objects() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    describe(&mut s, "svc", "services(default)", "web");
    s.term.expect("10.244.1.11:80,10.244.1.12:80");
    back(&mut s);

    describe(&mut s, "deploy", "deployments(default)", "web");
    s.term.expect("OldReplicaSets:");
    s.term.expect("web-7d9f8b6c5 (2/2 replicas created)");
    back(&mut s);

    describe(&mut s, "rs", "replicasets(default)", "web-7d9f8b6c5");
    s.term
        .expect("Pods Status:    2 Running / 0 Waiting / 0 Succeeded / 0 Failed");
    back(&mut s);

    describe(&mut s, "ing", "ingresses(default)", "web");
    s.term.expect("web:80 (10.244.1.11:80,10.244.1.12:80)");
    s.term.expect("services \"gone\" not found");
    back(&mut s);

    describe(&mut s, "nodes", "nodes", "k9rs-worker");
    s.term.expect("HolderIdentity:  k9rs-worker");
}
