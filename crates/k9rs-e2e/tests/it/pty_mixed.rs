//! Mixed-kind views through the real binary: actions on rows of several kinds,
//! metrics and live updates.
#![cfg(unix)]

use std::time::{Duration, Instant};

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::{Options, SHELL_PROMPT};

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether `resource` in `default` still holds an object called `name`.
fn holds(s: &Session, group: &str, resource: &str, name: &str) -> bool {
    let (_, list) = s.api.store().list(group, resource, Some("default"));
    list.iter().any(|o| o["metadata"]["name"] == name)
}

/// Wait for a row of `kind` named `web`. The title alone shows before the rows
/// of a slow view do, and a key pressed then has nothing to act on.
fn wait_for_row(s: &Session, kind: &str) {
    s.term
        .wait_until(WAIT, |screen| {
            screen.lines().any(|l| {
                let mut words = l.split_whitespace();
                words.any(|w| w == "web") && words.next() == Some(kind)
            })
        })
        .expect("the row");
}

#[test]
fn rows_of_a_mixed_view_scale_edit_and_delete_by_their_own_kind() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy,svc\r");
    s.term.expect("Service");
    s.term.expect("Deployment");
    // The footer offers what any of the kinds can do.
    s.term.expect("<s> scale");
    s.term.send("/web\r");
    s.term.expect_gone("kube-dns");
    wait_for_row(&s, "Deployment");
    wait_for_row(&s, "Service");
    // Both rows marked: one confirmation, one request per kind.
    s.term.send("kk j ");
    s.term.send("\x04");
    let dialog = s.term.expect("Delete 2 objects");
    assert!(
        dialog.contains("deployment default/web") && dialog.contains("service default/web"),
        "{dialog}"
    );
    s.term.send("\x1b");
    s.term.expect_gone("Delete 2 objects");
    // Restarting is only possible for one of the two: the other is named.
    s.term.send("r");
    s.term.expect("skipped (not possible): service default/web");
    s.term.send("\x1b");
    s.term.expect_gone("skipped (not possible)");
    s.term.send("\x04");
    s.term.expect("Delete 2 objects");
    s.term.send("y");
    s.term.expect("delete 2");
    s.term.send("delete 2\r");
    wait_until("both deleted", || {
        !holds(&s, "apps", "deployments", "web") && !holds(&s, "", "services", "web")
    });
}

#[test]
fn a_mixed_row_scales_opens_a_shell_and_runs_the_plugins_of_its_kind() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("plugins.yaml"),
            "plugins:\n  peek:\n    shortCut: Ctrl-T\n    description: peek-inside\n    \
             scopes: [services]\n    background: true\n    command: echo\n    \
             args: [ran-for, $RESOURCE_NAME, $NAME]\n",
        )
        .expect("plugins");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");

    s.term.send(":deploy,svc\r");
    s.term.expect("peek-inside");
    s.term.send("/web Deployment\r");
    // Let the filter land before acting on the row it leaves.
    wait_for_row(&s, "Deployment");
    s.term.send("s");
    s.term.expect("Scale deployment default/web");
    s.term.send("\x7f5\r");
    wait_until("scaled", || {
        let (_, list) = s.api.store().list("apps", "deployments", Some("default"));
        list.iter().any(|d| d["spec"]["replicas"] == 5)
    });
    s.term.send("\x1b");
    s.term.expect_gone("/web Deployment");
    s.term.send("/web Service\r");
    s.term.expect_gone("Deployment");
    s.term.send("\x14"); // ctrl-t: scoped to services
    s.term.expect("ran-for services web");

    // The plugin's output is a view of its own.
    s.term.send("\x1b");
    s.term.expect_gone("ran-for services web");
    s.term.send(":pods,svc\r");
    s.term.expect("crashloop");
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
    s.term.send("s");
    s.term.expect(SHELL_PROMPT.trim_end());
    s.term.send("exit\r");
    s.term.expect("exited");
}

/// A key that acts on a row must not be dropped without a word when there is
/// none: rows may still be on their way when it is pressed.
#[test]
fn a_key_that_needs_a_row_says_so_when_none_is_selected() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    // Services first: scaling is only offered by the second kind.
    for view in [":svc,deploy\r", ":deploy\r"] {
        s.term.send(view);
        s.term.expect("<s> scale");
        s.term.send("/nothing-is-called-this\r");
        s.term.expect_gone("web ");
        s.term.send("s");
        s.term.expect("Scale: no row is selected");
        s.term.send("y");
        s.term.expect("YAML: no row is selected");
        s.term.send("\x1b");
        s.term.expect_gone("/nothing-is-called-this");
    }
}

#[test]
fn pod_and_node_rows_show_usage_and_deleted_rows_go() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pods,nodes\r");
    let header = s.term.expect("KIND");
    assert!(header.contains("CPU") && header.contains("MEM"), "{header}");
    // A pod row and a node row both get the two figures before the age.
    let used = |screen: &str, name: &str| {
        screen.lines().filter(|l| l.contains(name)).any(|l| {
            let words: Vec<&str> = l.trim_matches([' ', '│']).split_whitespace().collect();
            words.len() > 3
                && words
                    .iter()
                    .rev()
                    .skip(1)
                    .take(2)
                    .all(|w| w.parse::<u64>().is_ok())
        })
    };
    s.term
        .wait_until(WAIT, |sc| used(sc, "crashloop") && used(sc, "k9rs-worker "))
        .expect("usage of both kinds");
    s.term.send("/crash\r");
    s.term.expect_gone("pending-pod");
    // Keys typed ahead of a confirmation are not taken as its answer.
    s.term.send("\x04");
    s.term.expect("Delete pod default/crashloop");
    s.term.send("y");
    s.term.expect_gone("CrashLoopBackOff");
}

/// Mixed views watch secrets and config maps by metadata only: editing a row
/// must still open the whole object.
#[test]
fn editing_a_metadata_watched_mixed_row_opens_the_whole_object() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().expect("tempdir");
    let seen = tmp.path().join("seen");
    let copy = seen.display().to_string();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let editor = home.join("editor.sh");
        std::fs::write(&editor, format!("#!/bin/sh\ncp \"$1\" '{copy}'\n")).expect("script");
        std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        vec![("EDITOR".into(), editor.display().to_string())]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":cm,secrets default\r");
    s.term.expect("Secret");
    s.term.send("/app-config\r");
    s.term.expect_gone("Secret ");
    s.term.send("e");
    wait_until("the editor ran", || {
        std::fs::read_to_string(&seen).is_ok_and(|t| t.contains("\ndata:"))
    });
}

#[test]
fn a_mixed_view_marks_rows_with_warnings() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pods,deploy\r");
    s.term.expect("Deployment");
    s.term.expect_gone(" EV ");
    s.term.send("W");
    s.term.expect(" EV ");
    s.term
        .wait_until(WAIT, |screen| {
            let marked = |name: &str| screen.lines().any(|l| l.contains(name) && l.contains('⚠'));
            marked("crashloop") && !marked("db-0")
        })
        .expect("only the warned pod is marked");
    s.term.send("W");
    s.term.expect_gone(" EV ");
    s.term.expect("Deployment");
}

#[test]
fn an_overriding_plugin_takes_its_key_from_its_own_kind_only() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("plugins.yaml"),
            "plugins:\n  mine:\n    shortCut: Shift-A\n    override: true\n    scopes: [services]\n    \
             background: true\n    command: echo\n    args: [age-key-taken]\n",
        )
        .expect("plugins");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":deploy,svc\r");
    s.term.expect("Service");
    s.term.send("/web Deployment\r");
    wait_for_row(&s, "Deployment");
    s.term.send("A"); // still sorts by age on a deployment
    s.term
        .wait_until(WAIT, |screen| {
            screen.contains("AGE↑") || screen.contains("AGE↓")
        })
        .expect("sorted by age");
    assert!(!s.term.screen().contains("age-key-taken"));
    s.term.send("\x1b");
    s.term.expect_gone("/web Deployment");
    s.term.send("/web Service\r");
    wait_for_row(&s, "Service");
    s.term.send("A");
    s.term.expect("age-key-taken");
}
