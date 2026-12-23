//! `:helm`, `:xray` and the diff views, driving the real binary.
#![cfg(unix)]

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::Options;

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

/// Fixtures plus a release stored in config maps.
fn configmap_release() -> Option<Session> {
    let opts = Options {
        extra_fixtures: vec![include_str!("fixtures/helm-configmap.yaml").to_owned()],
        ..Options::default()
    };
    let s = Session::start(opts, &[])?;
    s.term.expect("crashloop");
    Some(s)
}

#[test]
fn helm_lists_releases_stored_in_configmaps() {
    let Some(mut s) = configmap_release() else {
        return;
    };
    command(&mut s, "helm");
    // Both storage drivers in one table.
    s.term.expect("cm-chart-0.2.0");
    s.term.expect("shop-chart-1.2.0");
    // Sorted by name: broken, cmrel, shop.
    s.term.send("j");
    s.term.send("v");
    s.term.expect("replicaCount: 2");
    // All values: chart defaults (subchart and global tables) under the user's.
    s.term.send("a");
    s.term.expect("pullPolicy: Always");
    let screen = s.term.expect("port: 6379");
    assert!(screen.contains("registry: example.org"), "{screen}");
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
