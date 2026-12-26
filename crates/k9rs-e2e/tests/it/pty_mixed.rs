//! Mixed-kind views through the real binary: actions on rows of several kinds,
//! metrics and live updates.
#![cfg(unix)]

use crate::util::{editor, start, wait_for_row, wait_until, write_config};

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::{Options, SHELL_PROMPT};

const ESC: &str = "\x1b";

/// Whether `resource` in `default` still holds an object called `name`.
fn holds(s: &Session, group: &str, resource: &str, name: &str) -> bool {
    let (_, list) = s.api.store().list(group, resource, Some("default"));
    list.iter().any(|o| o["metadata"]["name"] == name)
}

#[test]
fn marked_rows_of_a_mixed_view_delete_by_their_own_kind() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy,svc\r");
    // The footer offers what any of the kinds can do.
    s.term.expect("<s> scale");
    s.term.send("/web\r");
    s.term.expect_gone("kube-dns");
    wait_for_row(&s, "web", "Deployment");
    wait_for_row(&s, "web", "Service");
    // Both rows marked: one confirmation, one request per kind.
    s.term.send("kk j ");
    s.term.send("\x04");
    let dialog = s.term.expect("Delete 2 objects");
    assert!(
        dialog.contains("deployment default/web") && dialog.contains("service default/web"),
        "{dialog}"
    );
    s.term.send(ESC);
    s.term.expect_gone("Delete 2 objects");
    // Restarting is only possible for one of the two: the other is named.
    s.term.send("r");
    s.term.expect("skipped (not possible): service default/web");
    s.term.send(ESC);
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
fn a_mixed_row_drills_edits_scales_and_runs_plugins_by_its_kind() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let seen = tmp.path().join("seen");
    let copy = seen.display().to_string();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(
            home,
            "plugins.yaml",
            "plugins:\n\
             \x20 peek: {shortCut: Ctrl-T, description: peek-inside, scopes: [services], background: true, command: echo, args: [ran-for, $RESOURCE_NAME, $NAME]}\n\
             \x20 mine: {shortCut: Shift-A, override: true, scopes: [services], background: true, command: echo, args: [age-key-taken]}\n",
        );
        let script = editor(home, &format!("cp \"$1\" '{copy}'\n"));
        vec![("EDITOR".into(), script.display().to_string())]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":pods,svc\r");
    s.term.expect("KIND");
    s.term.expect("Service");
    s.term.expect("crashloop");
    s.term.send(":workloads\r");
    s.term.expect("Deployment");
    s.term.expect_gone("crashloop");
    s.term.expect("2/2");
    // Rows of several kinds arrive in any order, so pin the cursor with a filter.
    s.term.send("/web Deployment\r");
    wait_for_row(&s, "web", "Deployment");
    s.term.send("\r"); // the deployment drills into its pods
    s.term.expect("pods(");
    s.term.expect("web-7d9f8b6");

    // Editing a row that is watched by metadata only opens the whole object.
    s.term.send(":cm,secrets default /app-config\r");
    wait_for_row(&s, "app-config", "ConfigMap");
    s.term.send("e");
    wait_until("the editor to get the data", || {
        std::fs::read_to_string(&seen).is_ok_and(|t| t.contains("\ndata:"))
    });

    s.term.send(":deploy,svc\r");
    s.term.expect("peek-inside");
    s.term.send("/web Deployment\r");
    wait_for_row(&s, "web", "Deployment");
    s.term.send("A"); // still sorts by age on a deployment
    s.term
        .wait_until(WAIT, |screen| {
            screen.contains("AGE↑") || screen.contains("AGE↓")
        })
        .expect("sorted by age");
    assert!(!s.term.screen().contains("age-key-taken"));
    s.term.send("s");
    s.term.expect("Scale deployment default/web");
    s.term.send("\x7f5\r");
    wait_until("scaled", || {
        let (_, list) = s.api.store().list("apps", "deployments", Some("default"));
        list.iter().any(|d| d["spec"]["replicas"] == 5)
    });
    s.term.send(ESC);
    s.term.expect_gone("] /web Deployment");

    s.term.send("/web Service\r");
    wait_for_row(&s, "web", "Service");
    s.term.send("A"); // the service's plugin takes the key
    s.term.expect("age-key-taken");
    s.term.send(ESC);
    s.term.expect_gone("age-key-taken");
    s.term.send("\x14"); // ctrl-t: scoped to services
    s.term.expect("ran-for services web");
    s.term.send(ESC);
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
        s.term.send(ESC);
        s.term.expect_gone("/nothing-is-called-this");
    }
}

#[test]
fn pod_and_node_rows_show_usage_and_deleted_rows_go() {
    let config = "k9rs:\n  metrics_interval_secs: 1\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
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
