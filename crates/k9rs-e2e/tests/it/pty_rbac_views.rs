//! Limited RBAC: views and actions show what is allowed and say what is not.
#![cfg(unix)]

use crate::util::start;
use k9rs_e2e::pty::{Session, WAIT, fail};
use k9rs_fakeapi::Options;

fn denying(deny: &[&str], args: &[&str]) -> Option<Session> {
    let opts = Options {
        deny: deny.iter().map(|s| (*s).to_owned()).collect(),
        ..Options::default()
    };
    start(opts, &[], args)
}

/// Lift every restriction and announce it as a new role binding would.
fn grant(s: &Session) {
    s.api.set_deny(&[]);
    let store = s.api.store();
    let res = store
        .find("rbac.authorization.k8s.io", "v1", "clusterrolebindings")
        .expect("known resource");
    let binding = serde_json::json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
        "metadata": {"name": "grant"},
        "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole",
                    "name": "view"},
    });
    store.create(&res, None, binding).expect("create");
}

#[test]
fn cluster_wide_refusals_fall_back_to_namespaces_until_granted() {
    let deny = [
        "list:pods:@cluster",
        "watch:pods:@cluster",
        "list:pods.metrics.k8s.io:@cluster",
        "list:nodes",
        "watch:nodes",
    ];
    let Some(mut s) = denying(&deny, &["-A"]) else {
        return;
    };
    s.term.expect("limited by RBAC");
    // Usage is asked namespace by namespace: the readable one has figures.
    let row = |t: &str| {
        t.lines()
            .find(|l| l.contains("db-0"))
            // STATUS, RESTARTS, then CPU.
            .and_then(|l| l.split_once("Running"))
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .is_some_and(|cpu| cpu.parse::<u32>().is_ok())
    };
    s.term
        .wait_until(WAIT, row)
        .unwrap_or_else(|t| fail("no usage", &t));
    assert!(!s.term.screen().contains("CPU and MEM are empty"));

    s.term.send(":capacity all\r");
    s.term.expect("you may not list nodes");
    s.term.expect("pods of default");
    s.term.send("\x1b");
    s.term.expect_gone("pods of default");
    s.term.expect("limited by RBAC");
    // The user is granted the list: the open table follows.
    grant(&s);
    s.term.expect("your permissions changed");
    s.term.expect_gone("limited by RBAC");
    s.term.expect("kube-system");
}

#[test]
fn refused_actions_are_greyed_out_and_mixed_views_skip_refused_kinds() {
    let Some(mut s) = denying(&["delete:pods", "list:secrets", "watch:secrets"], &[]) else {
        return;
    };
    // Still in the footer (on a terminal wide enough), after what is allowed.
    s.term.resize(40, 250);
    let screen = s.term.expect("> delete");
    let footer = screen.lines().rev().find(|l| l.contains("<e> edit"));
    let footer = footer.expect("footer");
    let at = |what: &str| footer.find(what).unwrap_or(usize::MAX);
    assert!(at("<e> edit") < at("delete"), "{footer}");
    s.term.send("\x10"); // ctrl-p
    s.term.expect("Command palette");
    s.term.send("delete");
    s.term.expect("(not allowed)");
    s.term.send("\x1b");
    s.term.expect_gone("Command palette");
    s.term.send("\x04");
    s.term.expect("Delete is not allowed");

    s.term.send(":cm,secrets default\r");
    s.term.expect("app-config");
    s.term.expect("limited by RBAC");
    s.term.expect("you may not list secrets");
    s.term.expect_gone("Secret  ");
    grant(&s);
    s.term.expect("your permissions changed");
    s.term.expect_gone("limited by RBAC");
    s.term.expect("Secret  ");
}

#[test]
fn helm_pulses_and_xray_say_what_they_may_not_list() {
    let deny = [
        "list:configmaps",
        "watch:configmaps",
        "list:deployments",
        "watch:deployments",
    ];
    let Some(mut s) = denying(&deny, &[]) else {
        return;
    };
    s.term.send(":helm default\r");
    s.term.expect("you may not list configmaps");
    s.term.expect("limited by RBAC");
    s.term.send(":pulses\r");
    // The other tiles fill; the refused one says why it does not.
    s.term.expect("no access (RBAC)");
    s.term.expect("run ");
    s.term.send(":xray pods default\r");
    s.term.expect("RBAC: you may not list");
    s.term.expect("crashloop");
}
