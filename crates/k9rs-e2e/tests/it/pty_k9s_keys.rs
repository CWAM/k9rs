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

#[test]
fn u_lists_what_uses_a_config_map_and_enter_goes_there() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.api
        .store()
        .seed(
            serde_json::json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "reader", "namespace": "default"},
            "spec": {"selector": {"matchLabels": {"app": "reader"}},
                "template": {"spec": {"containers": [{"name": "c", "image": "i",
                    "envFrom": [{"configMapRef": {"name": "app-config"}}]}]}}}}),
        )
        .expect("seed");
    s.term.send(":cm\r");
    s.term.expect("app-config");
    s.term.send("u");
    s.term.expect("used-by(app-config)");
    let screen = s.term.expect("reader");
    assert!(screen.contains("deployments"), "{screen}");
    s.term.send("\r");
    s.term.expect("metadata.name=reader[1]");
}

#[test]
fn n_copies_the_namespace_and_w_warps_to_it() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pods all\r");
    s.term.expect("json-logger");
    s.term.send("/etcd\r");
    s.term.expect_gone("crashloop");
    s.term.send("n");
    s.term.expect("copied namespace \"kube-system\"");
    s.term.send("w");
    s.term.expect("pods(kube-system)");
    s.term.expect("pods(kube-system)[3]");
    s.term.expect_gone("json-logger");
}

#[test]
fn r_renames_a_context_in_the_kubeconfig_after_confirmation() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let before = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    let commented = format!("# kept\n{before}");
    std::fs::write(s.kubeconfig(), &commented).expect("write");
    s.term.send(":ctx\r");
    s.term.expect("SERVER");
    // The cursor is on the first context, which is not the one in use.
    s.term.send("/system\r");
    s.term.send("r");
    s.term.expect("Rename context");
    s.term.send(&"\x7f".repeat(40));
    s.term.send("prod\r");
    let screen = s.term.expect("Write the kubeconfig");
    assert!(screen.contains("kubeconfig"), "{screen}");
    assert_eq!(std::fs::read_to_string(s.kubeconfig()).unwrap(), commented);
    s.term.send("y");
    s.term.expect("renamed k9rs-fake-system to prod");
    let after = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    assert!(after.starts_with("# kept\n"), "{after}");
    assert!(after.contains("- name: prod\n"), "{after}");
    let mut bak = s.kubeconfig().into_os_string();
    bak.push(".bak");
    assert_eq!(std::fs::read_to_string(bak).expect("backup"), commented);

    // The context in use: k9rs goes on under the new name.
    s.term.expect("k9rs-fake*");
    s.term.send("g");
    s.term.send("r");
    s.term.expect("Rename context k9rs-fake");
    s.term.send(&"\x7f".repeat(40));
    s.term.send("main\r");
    s.term.expect("Write the kubeconfig");
    s.term.send("y");
    s.term.expect("Context: main");
    let after = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    assert!(after.contains("current-context: main\n"), "{after}");
}

#[test]
fn log_keys_mark_widen_to_all_containers_and_save_with_ctrl_s() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    // A two-container pod: enter lists them, `l` reads the first alone.
    s.term.send("/fghij\r");
    s.term.expect_gone("crashloop");
    s.term.send("\r");
    s.term.expect("sidecar");
    s.term.send("l");
    s.term.expect("web-7d9f8b6c5-fghij:nginx");
    // `f` with it holds the view: the stream would soon push the mark away.
    s.term.send("mf");
    s.term.expect("--------------------");
    s.term.send("f");
    s.term.send("a");
    s.term.expect("[sidecar]");
    s.term.send("a");
    s.term.expect_gone("[sidecar]");
    s.term.send("K");
    s.term.expect("column lock");
    s.term.send("\x13");
    let screen = s.term.expect("saved ");
    assert!(screen.contains(".log"), "{screen}");
}

#[test]
fn shift_j_asks_among_several_owners_without_a_controller() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let owner = |kind: &str, name: &str| serde_json::json!({"apiVersion": "apps/v1", "kind": kind, "name": name});
    s.api
        .store()
        .seed(serde_json::json!({"apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "shared", "namespace": "default", "ownerReferences": [
                owner("Deployment", "web"), owner("StatefulSet", "db")]}}))
        .expect("seed");
    s.term.send(":cm\r");
    s.term.expect("shared");
    s.term.send("/shared\r");
    s.term.expect_gone("app-config");
    s.term.send("J");
    s.term.expect("Jump to");
    s.term.expect("Deployment: web");
    s.term.send("j\r");
    s.term.expect("metadata.name=db[1]");
}
