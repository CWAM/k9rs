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

/// Create a `default` namespace object from JSON, as another client would.
fn create(s: &Session, plural: &str, json: &str) {
    let store = s.api.store();
    let res = store.find("", "v1", plural).expect("known resource");
    let obj = serde_json::from_str(json).expect("fixture JSON");
    store.create(&res, Some("default"), obj).expect("create");
}

/// Fixtures plus a release stored in config maps.
fn configmap_release() -> Option<Session> {
    let opts = Options {
        extra_fixtures: vec![include_str!("../fixtures/helm-configmap.yaml").to_owned()],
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
    // Where the cursor is depends on which driver answered first.
    s.term.send("/cmrel\r");
    s.term.expect_gone("shop-chart");
    s.term.send("v");
    s.term.expect("replicaCount: 2");
    // All values: chart defaults (subchart and global tables) under the user's.
    s.term.send("a");
    s.term.expect("pullPolicy: Always");
    let screen = s.term.expect("port: 6379");
    assert!(screen.contains("registry: example.org"), "{screen}");
}

#[test]
fn helm_diff_follows_upgrades_while_open() {
    let Some(mut s) = configmap_release() else {
        return;
    };
    command(&mut s, "helm");
    s.term.expect("cm-chart-0.2.0");
    // Where the cursor is depends on which driver answered first.
    s.term.send("/cmrel\r");
    s.term.expect_gone("shop-chart");
    s.term.send("D");
    s.term.expect("replicas: 2");
    // `helm upgrade` elsewhere.
    create(
        &s,
        "configmaps",
        include_str!("../fixtures/helm-configmap-v3.json"),
    );
    s.term.expect("default/cmrel:3 vs :2");
    s.term.expect("replicas: 7");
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
fn a_diff_of_two_objects_follows_both() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(
        &mut s,
        "diff cm/app-config default @k9rs-fake-system -n kube-system",
    );
    s.term.expect("LOG_LEVEL: debug");
    let store = s.api.store();
    let res = store.find("", "v1", "configmaps").expect("configmaps");
    let set = |namespace: &str, value: &str| {
        store
            .update(&res, Some(namespace), "app-config", |obj| {
                obj["data"]["LOG_LEVEL"] = value.into();
                Ok(())
            })
            .expect("update");
    };
    set("default", "trace");
    s.term.expect("LOG_LEVEL: trace");
    set("kube-system", "error");
    s.term.expect("LOG_LEVEL: error");
    store
        .delete(&res, Some("kube-system"), "app-config")
        .expect("delete");
    s.term.expect("(deleted; this is its last state)");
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
    // History reopens the same comparison, not one for the row now selected.
    s.term.send("[");
    s.term.expect_gone("app-config kube-system → default");
    s.term.send("]");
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

#[test]
fn last_applied_diff_is_live_and_names_field_owners() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let applied = r#"{\"apiVersion\":\"v1\",\"kind\":\"ConfigMap\",\"metadata\":{\"name\":\"owned\",\"namespace\":\"default\"},\"data\":{\"colour\":\"blue\"}}"#;
    create(
        &s,
        "configmaps",
        &format!(
            r#"{{"apiVersion": "v1", "kind": "ConfigMap", "metadata": {{"name": "owned",
                "namespace": "default",
                "annotations": {{"kubectl.kubernetes.io/last-applied-configuration": "{applied}"}},
                "managedFields": [{{"manager": "tuner", "operation": "Update",
                    "fieldsType": "FieldsV1", "fieldsV1": {{"f:data": {{"f:colour": {{}}}}}}}}]}},
                "data": {{"colour": "green"}}}}"#
        ),
    );
    command(&mut s, "cm default /owned");
    s.term
        .wait_until(WAIT, |sc| sc.lines().any(|l| l.contains("│owned ")))
        .expect("the config map row");
    s.term.send("y");
    s.term.expect("colour: green");
    s.term.send("D");
    let screen = s.term.expect("colour: blue");
    let owned = |sc: &str, value: &str| {
        sc.lines()
            .any(|l| l.contains("tuner") && l.contains(&format!("colour: {value}")))
    };
    assert!(owned(&screen, "green"), "{screen}");

    // Someone else changes the object: the open diff follows.
    let store = s.api.store();
    let res = store.find("", "v1", "configmaps").expect("configmaps");
    store
        .update(&res, Some("default"), "owned", |obj| {
            obj["data"]["colour"] = "red".into();
            Ok(())
        })
        .expect("update");
    s.term
        .wait_until(WAIT, |sc| owned(sc, "red"))
        .expect("live diff with the new value");
    // `m` hides the owners and stays in the diff.
    s.term.send("m");
    s.term.expect_gone("tuner");
    s.term.expect("colour: blue");
}

#[test]
fn secrets_are_listed_by_metadata_and_table_and_fetched_when_opened() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "secrets default");
    s.term.expect("helm.sh/release.v1");
    create(
        &s,
        "secrets",
        r#"{"apiVersion": "v1", "kind": "Secret", "metadata": {"name": "aaa-new",
            "namespace": "default"}, "type": "example.org/token",
            "data": {"token": "aHVudGVyMg=="}}"#,
    );
    // The new secret arrives through the watch, its TYPE through the Table.
    let screen = s.term.expect("example.org/token");
    assert!(screen.contains("aaa-new"), "{screen}");
    // The cursor stayed on the first row's object; the new one is above it.
    // Opening it fetches the whole object.
    s.term.send("k");
    s.term.send("x");
    s.term.expect("token: hunter2");
}

/// The tree rows take the keys of table rows.
#[test]
fn xray_nodes_describe_log_shell_edit_and_delete() {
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
    command(&mut s, "xray deploy default");
    s.term.expect("Pod/web-7d9f8b6c5-abcde");
    s.term.send("d"); // the deployment under the cursor
    s.term.expect("Replicas:");
    back(&mut s, "Replicas:");
    s.term.send("e");
    s.term.expect("no changes");
    let edited = std::fs::read_to_string(&seen).expect("the editor ran");
    assert!(edited.contains("kind: Deployment"), "{edited}");
    // Deployment, ReplicaSet, then the first pod.
    s.term.send("jj");
    s.term.send("s");
    s.term.expect(k9rs_fakeapi::SHELL_PROMPT.trim_end());
    s.term.send("exit\r");
    s.term.expect("exited");
    s.term.send("l");
    s.term.expect("logs default/web-7d9f8b6c5-abcde");
    back(&mut s, "logs default/web-7d9f8b6c5-abcde");
    s.term.send("\x04");
    s.term.expect("Delete pod default/web-7d9f8b6c5-abcde");
    s.term.send("y");
    s.term.expect_gone("Pod/web-7d9f8b6c5-abcde");
}

/// A custom resource that owns a pod and is owned by a deployment is found
/// through the pod's owner reference.
#[test]
fn xray_follows_owner_references_to_custom_resources() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let store = s.api.store();
    let find = |group: &str, version: &str, plural: &str| {
        store.find(group, version, plural).expect("known resource")
    };
    let (_, deployments) = store.list("apps", "deployments", Some("default"));
    let web = deployments
        .iter()
        .find(|d| d["metadata"]["name"] == "web")
        .expect("web");
    let widgets = find("demo.k9rs.dev", "v1", "widgets");
    let middle = store
        .create(
            &widgets,
            Some("default"),
            serde_json::json!({"apiVersion": "demo.k9rs.dev/v1", "kind": "Widget",
                "metadata": {"name": "middle", "ownerReferences": [{"apiVersion": "apps/v1",
                    "kind": "Deployment", "name": "web", "uid": web["metadata"]["uid"]}]}}),
        )
        .expect("widget");
    store
        .create(
            &find("", "v1", "pods"),
            Some("default"),
            serde_json::json!({"apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": "under-widget", "ownerReferences": [{
                    "apiVersion": "demo.k9rs.dev/v1", "kind": "Widget", "name": "middle",
                    "uid": middle["metadata"]["uid"]}]},
                "spec": {"containers": [{"name": "c", "image": "busybox"}]}}),
        )
        .expect("pod");
    command(&mut s, "xray deploy default");
    s.term.expect("Widget/middle");
    s.term.expect("Pod/under-widget");
}

#[test]
fn history_returns_to_helm_pages_and_matching_logs() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "helm");
    s.term.expect("broken-chart-1.1.0");
    s.term.send("jv");
    s.term.expect("# user values");
    s.term.send("[");
    s.term.expect_gone("# user values");
    s.term.expect("broken-chart");
    s.term.send("]");
    s.term.expect("# user values");
    s.term.send("[");
    s.term.expect_gone("# user values");

    command(&mut s, "logs /fghij");
    s.term.expect("web-7d9f8b6c5-fghij/sidecar");
    s.term.send("[");
    s.term.expect_gone("fghij/sidecar");
    s.term.send("]");
    s.term.expect("web-7d9f8b6c5-fghij/sidecar");
}

/// No owner reference leads to this kind: it is watched on its own account.
#[test]
fn xray_shows_a_custom_resource_that_owns_nothing() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let store = s.api.store();
    let (_, deployments) = store.list("apps", "deployments", Some("default"));
    let web = deployments
        .iter()
        .find(|d| d["metadata"]["name"] == "web")
        .expect("web");
    let widgets = store
        .find("demo.k9rs.dev", "v1", "widgets")
        .expect("widgets");
    store
        .create(
            &widgets,
            Some("default"),
            serde_json::json!({"apiVersion": "demo.k9rs.dev/v1", "kind": "Widget",
                "metadata": {"name": "leaf", "ownerReferences": [{"apiVersion": "apps/v1",
                    "kind": "Deployment", "name": "web", "uid": web["metadata"]["uid"]}]}}),
        )
        .expect("widget");
    command(&mut s, "xray deploy default");
    s.term.expect("Widget/leaf");
}

/// `:xray deploy`, with the cursor on the first pod (below the deployment and
/// its replica set).
fn xray_on_a_pod(s: &mut Session) {
    command(s, "xray deploy default");
    s.term.expect("Pod/web-7d9f8b6c5-abcde");
    s.term.send("jj");
}

#[test]
fn xray_marked_nodes_are_deleted_together() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    xray_on_a_pod(&mut s);
    // Mark the pod, then the next one (past the first's service account).
    s.term.send(" jj ");
    s.term.send("\x04");
    let dialog = s.term.expect("Delete 2 pods");
    for pod in ["web-7d9f8b6c5-abcde", "web-7d9f8b6c5-fghij"] {
        assert!(dialog.contains(&format!("default/{pod}")), "{dialog}");
    }
    s.term.send("y");
    s.term.expect("delete 2");
    s.term.send("delete 2\r");
    // The fake cluster's controller is off: they stay gone.
    s.term.expect_gone("Pod/web-7d9f8b6c5-abcde");
    s.term.expect_gone("Pod/web-7d9f8b6c5-fghij");
}

#[test]
fn xray_forwards_a_port_of_a_node_and_debugs_it() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    xray_on_a_pod(&mut s);
    s.term.send("F"); // shift-f
    s.term.expect("Local port");
    // Port, address, then the local port: replace "80" by 0 (pick a free one).
    s.term.send("\r\r\x7f\x7f0\r\r");
    s.term.expect("forwarding localhost:");
    command(&mut s, "pf");
    s.term.expect("pod/web-7d9f8b6c5-abcde");
    back(&mut s, "CONNS");
    s.term.expect("Pod/web-7d9f8b6c5-abcde");
    s.term.send("D"); // shift-d: a debug container in the pod
    s.term.expect("Target container");
    // Image, target, profile: the defaults.
    s.term.send("\r\r\r");
    s.term.expect(k9rs_fakeapi::SHELL_PROMPT.trim_end());
    s.term.send("exit\r");
    s.term.expect("exited");
    let debugged = || {
        let (_, pods) = s.api.store().list("", "pods", Some("default"));
        pods.iter().any(|p| {
            p["metadata"]["name"] == "web-7d9f8b6c5-abcde"
                && p["spec"]["ephemeralContainers"].is_array()
        })
    };
    assert!(debugged(), "{}", s.term.screen());
}
