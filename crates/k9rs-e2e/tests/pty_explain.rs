//! PTY tests of the `kubectl explain` browser.
#![cfg(unix)]

use std::path::Path;

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

const ESC: &str = "\x1b";

#[test]
fn explain_browses_searches_and_opens_at_a_path() {
    let Some(mut s) = Session::start_ready() else {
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
}

#[test]
fn explain_reads_crd_schemas_from_a_yaml_view_with_a_remapped_key() {
    let setup = |home: &Path| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("keymap.yaml"),
            "detail:\n  detail.explain: ctrl-x\n",
        )
        .expect("keymap");
        Vec::new()
    };
    let Some(mut s) = Session::start_with(Options::default(), &[], setup) else {
        return;
    };
    s.term.expect("crashloop");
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
fn a_jump_with_an_unknown_function_is_warned_about_and_others_work() {
    let setup = |home: &Path| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("jumps.yaml"),
            "jumps:\n  apps/v1/deployments:\n    targetGVR: v1/configmaps\n    \
             fieldSelector: 'metadata.name={{ if .spec.replicas }}app-config{{ end }}'\n  \
             v1/services:\n    targetGVR: v1/pods\n    \
             labelSelector: 'app={{ lower .metadata.name }}'\n",
        )
        .expect("jumps");
        Vec::new()
    };
    let Some(mut s) = Session::start_with(Options::default(), &[], setup) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":warnings\r");
    s.term.expect("labelSelector: unknown function");
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("\r");
    s.term.expect("app-config");
}
