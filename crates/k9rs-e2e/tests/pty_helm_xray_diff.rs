//! `:helm`, `:xray` and the diff views, driving the real binary.
#![cfg(unix)]

use k9rs_e2e::pty::{Session, WAIT};

/// Type a `:command`.
fn command(s: &mut Session, line: &str) {
    s.term.send(&format!(":{line}\r"));
}

/// Esc, then wait for the view showing `gone` to close.
fn back(s: &mut Session, gone: &str) {
    s.term.send("\x1b");
    s.term.expect_gone(gone);
}

#[test]
fn helm_releases_history_values_and_diff() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "helm");
    s.term.expect("shop-chart-1.2.0");
    let screen = s.term.expect("broken-chart-1.1.0");
    assert!(screen.contains("failed"), "{screen}");
    // Number keys switch namespaces here too: `0` is all of them.
    assert!(screen.contains("helm(default)"), "{screen}");
    s.term.send("0");
    s.term.expect_gone("helm(default)");
    s.term.expect("broken-chart-1.1.0");
    // Sorted by namespace and name: `broken`, then `shop`.
    s.term.send("j");
    s.term.send("\r");
    s.term.expect("Install complete");
    s.term.expect("Upgrade complete");
    // Back to the releases, then the values of the deployed revision.
    back(&mut s, "Upgrade complete");
    s.term.expect("broken-chart");
    s.term.send("v");
    s.term.expect("# user values");
    s.term.expect("replicaCount: 3");
    s.term.send("a");
    s.term.expect("port: 80");
    back(&mut s, "port: 80");
    s.term.expect("broken-chart");
    s.term.send("D");
    let screen = s.term.expect("vs :1");
    assert!(screen.contains('+'), "{screen}");
    s.term.expect("replicaCount: 1");
    back(&mut s, "vs :1");
    s.term.send("m");
    s.term.expect("# Source: shop-chart");
}

#[test]
fn xray_shows_the_owner_chain_with_guides() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "xray deploy default");
    s.term.expect("Deployment/web");
    s.term.expect("└─ ▾ ReplicaSet/web-7d9f8b6c5");
    s.term.expect("Pod/web-7d9f8b6c5-abcde");
    // Enter opens the node's YAML.
    s.term.send("\r");
    s.term.expect("replicas: 2");
}

#[test]
fn shift_x_roots_the_tree_at_the_selected_row() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("X");
    s.term.expect("Pod/");
}

#[test]
fn yaml_view_diffs_against_last_applied() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "deploy default");
    // Wait for the deployments rows, not just any text of the pods view.
    s.term
        .wait_until(WAIT, |sc| {
            sc.contains("UP-TO-DATE") && sc.lines().any(|l| l.contains("web ") && l.contains("2/2"))
        })
        .expect("deployments table");
    s.term.send("y");
    s.term.expect("last-applied-configuration");
    s.term.send("D");
    // The gutter marks the replica count that drifted from the manifest.
    let screen = s.term.expect("replicas: 1");
    assert!(
        screen.lines().any(|l| l.trim_start().contains("+ ")),
        "{screen}"
    );
    s.term.send("D");
    s.term.expect("last-applied-configuration");
}

#[test]
fn diff_compares_an_object_across_namespaces() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "diff cm/app-config default kube-system");
    s.term.expect("LOG_LEVEL: debug");
    s.term.expect("LOG_LEVEL: info");
}

#[test]
fn diff_across_contexts_uses_the_selected_rows_namespace() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "cm -A /app-config");
    s.term.expect("kube-system");
    // The rows are sorted by namespace: the second one is kube-system.
    s.term.send("j");
    command(&mut s, "diff cm/app-config default");
    s.term.expect("app-config kube-system → default");
    s.term.send("q");
    command(&mut s, "diff cm/app-config @k9rs-fake-system");
    s.term.expect("@k9rs-fake-system kube-system");
    s.term.expect("no differences");
}

#[test]
fn a_diff_with_an_unreachable_context_can_be_cancelled() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    // Accepts connections and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", silent.local_addr().expect("address"));
    let text = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    let text = text
        .replace(
            "clusters:\n",
            &format!("clusters:\n- name: silent\n  cluster:\n    server: {url}\n"),
        )
        .replace(
            "contexts:\n",
            "contexts:\n- name: silent\n  context:\n    cluster: silent\n    user: fake\n",
        );
    std::fs::write(s.kubeconfig(), text).expect("write kubeconfig");
    command(&mut s, "ctx");
    s.term.expect("silent");
    s.term.send("q");
    command(&mut s, "diff cm/app-config @silent");
    s.term.expect("connecting to @silent");
    s.term.send("\x1b");
    s.term.expect_gone("connecting to @silent");
    // The controller was never waiting for that connection.
    command(&mut s, "deploy");
    s.term.expect("UP-TO-DATE");
}
