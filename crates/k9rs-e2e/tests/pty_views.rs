//! PTY tests of view behaviour: filters, namespace keys, help, logs, describe,
//! plugins, the terminal title and per-context skins.
#![cfg(unix)]

use std::path::Path;
use std::time::Duration;

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

/// Write `text` to `<config dir>/<path>`.
fn config(home: &Path, path: &str, text: &str) {
    let p = home.join("config/k9rs").join(path);
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, text).expect("write config");
}

fn start_with(setup: impl FnOnce(&Path) -> Vec<(String, String)>) -> Option<Session> {
    let s = Session::start_with(Options::default(), &[], setup)?;
    s.term.expect("crashloop");
    Some(s)
}

/// Give a key press that should do nothing the time to do something.
fn settle() {
    std::thread::sleep(Duration::from_millis(500));
}

/// Move the cursor to the crashloop pod.
fn select_crashloop(s: &mut Session) {
    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
}

#[test]
fn a_filter_error_disappears_once_the_filter_parses() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/-l\r");
    s.term.expect("expected a label selector");
    s.term.send("/-l app=web\r");
    s.term.expect_gone("expected a label selector");
    s.term.expect_gone("crashloop");
}

#[test]
fn number_keys_switch_between_all_and_favourite_namespaces() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.expect("<0> all <1> default");
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("0");
    s.term.expect("coredns");
    s.term.expect("NS: all");
    s.term.send("1");
    s.term.expect_gone("coredns");
    s.term.expect("NS: default");
    // A new namespace becomes favourite number 1.
    s.term.send(":ns kube-system\r");
    s.term.expect("<1> kube-system <2> default");
    s.term.expect("coredns");
    s.term.send("2");
    s.term.expect_gone("coredns");
    // The table replaced itself: Esc goes back to the pods underneath.
    s.term.send("\x1b");
    s.term.expect("crashloop");
}

#[test]
fn favourites_come_from_the_context_config() {
    let Some(mut s) = start_with(|home| {
        config(
            home,
            "clusters/k9rs-fake/k9rs-fake/config.yaml",
            "k9s:\n  namespace:\n    lockFavorites: true\n    favorites: [demo, kube-system]\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("<1> demo <2> kube-system");
    s.term.send("2");
    s.term.expect("NS: kube-system");
}

#[test]
fn yaml_and_logs_keys_do_nothing_on_help_rows() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":help\r");
    s.term.expect("open a resource list");
    s.term.send("ydl");
    settle();
    let screen = s.term.screen();
    assert!(!screen.contains("is gone"), "{screen}");
    assert!(screen.contains("open a resource list"), "{screen}");
}

#[test]
fn logs_of_a_multi_container_pod_offer_a_picker() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/fghij\r");
    s.term.expect_gone("pending-pod");
    s.term.send("l");
    let screen = s.term.expect("Logs of which container?");
    for item in ["all containers", "nginx", "sidecar"] {
        assert!(screen.contains(item), "missing {item:?} in:\n{screen}");
    }
    // Third item: the sidecar.
    s.term.send("jj\r");
    s.term.expect("default/web-7d9f8b6c5-fghij:sidecar");
}

#[test]
fn d_on_a_pod_describes_it_and_m_keeps_the_events() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    select_crashloop(&mut s);
    s.term.send("d");
    let screen = s.term.expect("Containers:");
    assert!(screen.contains("Service Account:"), "{screen}");
    s.term.send("G");
    s.term.expect("Events:");
    s.term.expect("Back-off restarting");
    // Toggling managed fields re-renders the view; nothing is lost.
    s.term.send("m");
    s.term.expect("Back-off restarting");
    s.term.send("g");
    s.term.expect("Containers:");
}

#[test]
fn d_on_a_custom_resource_uses_the_generic_describer() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":widgets\r");
    s.term.expect("sprocket");
    s.term.send("d");
    let screen = s.term.expect("Spec:");
    for want in ["API Version:", "Color:  blue", "Events:"] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
}

#[test]
fn override_plugins_take_built_in_keys_and_others_are_reported() {
    let Some(mut s) = start_with(|home| {
        config(
            home,
            "plugins.yaml",
            "plugins:\n  mine:\n    shortCut: y\n    override: true\n    scopes: [pods]\n    background: true\n    command: echo\n    args: [override-ran, $NAME]\n  shy:\n    shortCut: d\n    scopes: [pods]\n    command: echo\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term
        .expect("plugin skipped, its key is built in: shy (d)");
    select_crashloop(&mut s);
    s.term.send("y");
    s.term.expect("override-ran crashloop");
    s.term.send("q");
    s.term.expect_gone("override-ran");
    // Without `override` the built-in wins.
    s.term.send("d");
    s.term.expect("Containers:");
}

#[test]
fn container_views_offer_their_plugins() {
    let Some(mut s) = start_with(|home| {
        config(
            home,
            "plugins.yaml",
            "plugins:\n  peek:\n    shortCut: Ctrl-T\n    description: peek-inside\n    scopes: [containers]\n    background: true\n    command: echo\n    args: [ran-for, $NAMESPACE, $POD, $NAME]\n",
        );
        Vec::new()
    }) else {
        return;
    };
    select_crashloop(&mut s);
    s.term.send("\r");
    s.term.expect("busybox:1.36");
    s.term.expect("peek-inside");
    s.term.send("\x14"); // ctrl-t
    s.term.expect("ran-for default crashloop fail");
}

#[test]
fn the_terminal_title_is_set_again_after_the_editor() {
    use std::os::unix::fs::PermissionsExt;
    let Some(mut s) = start_with(|home| {
        let editor = home.join("editor.sh");
        std::fs::write(&editor, "#!/bin/sh\nprintf '\\033]0;editor-title\\007'\n").expect("write");
        std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        vec![("KUBE_EDITOR".into(), editor.display().to_string())]
    }) else {
        return;
    };
    select_crashloop(&mut s);
    s.term.send("e");
    s.term.expect("no changes");
    let out = s.term.output();
    let after = &out[out.rfind("editor-title").expect("the editor ran")..];
    assert!(
        after.contains("\x1b]0;k9rs: k9rs-fake/default\x07"),
        "{after:?}"
    );
}

#[test]
fn switching_context_applies_that_contexts_skin() {
    let Some(mut s) = start_with(|home| {
        config(
            home,
            "skins/blue.yaml",
            "k9s:\n  body:\n    bgColor: '#0000ff'\n  views:\n    table:\n      bgColor: '#0000ff'\n",
        );
        config(
            home,
            "clusters/k9rs-fake/k9rs-fake-system/config.yaml",
            "k9s:\n  skin: blue\n",
        );
        Vec::new()
    }) else {
        return;
    };
    // An empty cell in the middle of the table.
    let plain = s.term.background(30, 100);
    s.term.send(":ctx k9rs-fake-system\r");
    s.term.expect("Context: k9rs-fake-system");
    s.term.expect("coredns");
    assert_ne!(s.term.background(30, 100), plain);
    s.term.send(":ctx k9rs-fake\r");
    s.term.expect("crashloop");
    assert_eq!(s.term.background(30, 100), plain);
}

#[test]
fn shift_w_marks_the_rows_with_recent_warnings() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.expect_gone(" EV ");
    s.term.send("W");
    s.term.expect(" EV ");
    let marked =
        |screen: &str, name: &str| screen.lines().any(|l| l.contains(name) && l.contains('⚠'));
    s.term
        .wait_until(k9rs_e2e::pty::WAIT, |sc| {
            marked(sc, "crashloop") && !marked(sc, "db-0")
        })
        .expect("the crashlooping pod is marked");
    s.term.send("W");
    s.term.expect_gone(" EV ");
}

#[test]
fn event_markers_can_be_on_from_the_start() {
    let Some(s) = start_with(|home| {
        config(home, "config.yaml", "k9s:\n  ui:\n    eventMarkers: true\n");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect(" EV ");
    s.term.expect("⚠");
}
