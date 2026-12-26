//! PTY tests of `describe`, the `kubectl explain` browser and custom jumps.
#![cfg(unix)]

use crate::util::start;
use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::Options;

const ESC: &str = "\x1b";

/// Esc out of the description, and wait: a key sent right behind Esc would
/// read as alt-key.
fn back(s: &mut Session) {
    s.term.send(ESC);
    s.term.expect_gone("describe default");
}

/// Open `command`'s table, filter it to `row` and describe that row.
fn describe(s: &mut Session, command: &str, title: &str, row: &str) {
    // An empty command keeps the table on screen.
    if !command.is_empty() {
        s.term.send(&format!(":{command}\r"));
    }
    // Wait for the row itself: its name also shows in the crumbs of the view
    // before, and a key pressed before the rows arrive has nothing to act on.
    let listed = |sc: &str| sc.contains(&format!("┌ {title}")) && sc.contains(&format!("│{row} "));
    s.term.wait_until(WAIT, listed).expect("the row");
    s.term.send(&format!("/{row}\r"));
    // The frame title counts the rows: `┌ nodes[2] /k9rs-worker`.
    s.term
        .wait_until(WAIT, |sc| {
            sc.lines()
                .any(|l| l.contains(&format!("┌ {title}[")) && l.contains(&format!("] /{row} ")))
        })
        .expect("the filtered table");
    s.term.send("d");
}

#[test]
fn describe_shows_the_object_and_what_relates_to_it() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    describe(&mut s, "", "pods(default)", "crashloop");
    let screen = s.term.expect("Containers:");
    assert!(screen.contains("Service Account:"), "{screen}");
    s.term.send("G");
    s.term.expect("Back-off restarting");
    // Toggling managed fields re-renders the view; nothing is lost.
    s.term.send("m");
    s.term.expect("Back-off restarting");
    s.term.send("g");
    s.term.expect("Containers:");
    back(&mut s);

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

    // A custom resource uses the generic describer.
    describe(&mut s, "widgets", "widgets(default)", "sprocket");
    let screen = s.term.expect("Spec:");
    for want in ["API Version:", "Color:  blue", "Events:"] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
    back(&mut s);

    describe(&mut s, "nodes", "nodes", "k9rs-worker");
    s.term.expect("HolderIdentity:  k9rs-worker");
}

#[test]
fn explain_browses_searches_and_reads_crd_schemas() {
    let keymap = "detail:\n  detail.explain: ctrl-x\n";
    let Some(mut s) = start(Options::default(), &[("keymap.yaml", keymap)], &[]) else {
        return;
    };
    // The key, on a table: the kind of the table.
    s.term.send("\x0f");
    s.term.expect("explain pods");
    s.term.expect("▸ spec");
    // Down to spec (apiVersion, kind, metadata, spec) and into it.
    s.term.send("jjj\r");
    s.term.expect("explain pods.spec");
    s.term.expect("-required-");
    s.term.expect("restartPolicy");
    // Search field names below, and jump to the hit.
    s.term.send("/pullpol\r");
    s.term.expect("containers.imagePullPolicy");
    s.term.send("\r");
    s.term.expect("explain pods.spec.containers");
    s.term.expect("enum: Always, IfNotPresent, Never");
    // Backspace and Esc go up; Esc at the top closes.
    s.term.send("\x7f");
    s.term.expect_gone("explain pods.spec.containers");
    s.term.send(ESC);
    s.term.expect_gone("explain pods.spec");
    s.term.send(ESC);
    // The wasted-Esc trap: a search must not leave a filter behind.
    s.term.expect_gone("explain pods");
    s.term.expect("crashloop");

    s.term.send(":explain deploy.spec.strategy\r");
    s.term.expect("explain deployments.apps.spec.strategy");
    s.term.expect("enum: Recreate, RollingUpdate");
    s.term.send(":explain deploy.spec.nope\r");
    s.term.expect("no field spec.nope");
    s.term.send(":explain nonsense\r");
    s.term.expect("unknown resource \"nonsense\"");

    // From a YAML view of a custom resource, with the remapped key.
    s.term.send(":widgets\r");
    s.term.expect("sprocket");
    s.term.send("y");
    s.term.expect("color: blue");
    s.term.send("\x18");
    s.term.expect("explain widgets.demo.k9rs.dev");
    s.term.expect("A widget of the demo cluster.");
    s.term.send("G\r");
    s.term.expect("explain widgets.demo.k9rs.dev.spec");
    s.term.expect("enum: red, blue, green");
    s.term.send("j");
    s.term.expect("default: 1");
}

#[test]
fn enter_follows_custom_jumps_and_a_broken_one_is_warned_about() {
    // `widgets` has no descriptor: its rows carry metadata only, so the field
    // selector goes to the API server.
    let jumps = "jumps:\n  apps/v1/deployments:\n    targetGVR: v1/services\n    \
        fieldSelector: 'metadata.name={{ if .spec.replicas }}{{.metadata.name}}{{ end }}'\n  \
        apps/v1/replicasets:\n    targetGVR: demo.k9rs.dev/v1/widgets\n    targetNamespace: all\n    \
        fieldSelector: spec.size=3\n  \
        v1/services:\n    targetGVR: v1/pods\n    labelSelector: 'app={{ lower .metadata.name }}'\n";
    let Some(mut s) = start(Options::default(), &[("jumps.yaml", jumps)], &[]) else {
        return;
    };
    s.term.send(":warnings\r");
    s.term.expect("labelSelector: unknown function");
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("/web\r");
    s.term.expect("2/2");
    s.term.send("\r");
    s.term.expect("CLUSTER-IP");
    s.term.expect("web");
    s.term.expect_gone("web-7d9f8b6c5");

    s.term.send(":rs\r");
    s.term.expect("web-7d9f8b6c5");
    s.term.send("/web\r");
    s.term.expect("] /web ");
    s.term.send("\r");
    s.term.expect("spec.size=3");
    s.term.expect("sprocket");
    let screen = s.term.screen();
    assert!(!screen.contains(" cog "), "{screen}");
}
