//! Limited RBAC in views made of several kinds: mixed, `:helm`, `:pulses` and
//! `:xray` show what is allowed and say what is not.
#![cfg(unix)]

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;

fn start(deny: &[&str]) -> Option<Session> {
    let opts = Options {
        deny: deny.iter().map(|s| (*s).to_owned()).collect(),
        ..Options::default()
    };
    let s = Session::start(opts, &[])?;
    s.term.expect("crashloop");
    Some(s)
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
fn a_mixed_view_leaves_out_what_may_not_be_listed_until_it_may() {
    let Some(mut s) = start(&["list:secrets", "watch:secrets"]) else {
        return;
    };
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
    let Some(mut s) = start(&[
        "list:configmaps",
        "watch:configmaps",
        "list:deployments",
        "watch:deployments",
    ]) else {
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
