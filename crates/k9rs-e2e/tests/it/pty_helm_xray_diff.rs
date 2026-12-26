//! `:helm`, `:xray` and the diff views, driving the real binary.
#![cfg(unix)]

use crate::util::editor;
use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::{Options, SHELL_PROMPT};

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
fn helm_releases_in_configmaps_are_listed_and_followed_across_upgrades() {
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
    back(&mut s, "port: 6379");
    s.term.expect("cm-chart-0.2.0");
    s.term.send("D");
    s.term.expect("replicas: 2");
    // `helm upgrade` elsewhere: the open diff follows.
    create(
        &s,
        "configmaps",
        include_str!("../fixtures/helm-configmap-v3.json"),
    );
    s.term.expect("default/cmrel:3 vs :2");
    s.term.expect("replicas: 7");
}

/// Owner chains, a custom resource that owns a pod (found through the pod's
/// owner reference) and one that owns nothing (watched on its own account).
#[test]
fn xray_shows_owner_chains_custom_resources_included() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    // shift-x roots the tree at the selected row.
    s.term.send("X");
    s.term.expect("Pod/");
    let store = s.api.store();
    let (_, deployments) = store.list("apps", "deployments", Some("default"));
    let web = deployments
        .iter()
        .find(|d| d["metadata"]["name"] == "web")
        .expect("web");
    let widgets = store
        .find("demo.k9rs.dev", "v1", "widgets")
        .expect("widgets");
    let widget = |name: &str| {
        store
            .create(
                &widgets,
                Some("default"),
                serde_json::json!({"apiVersion": "demo.k9rs.dev/v1", "kind": "Widget",
                    "metadata": {"name": name, "ownerReferences": [{"apiVersion": "apps/v1",
                        "kind": "Deployment", "name": "web", "uid": web["metadata"]["uid"]}]}}),
            )
            .expect("widget")
    };
    let middle = widget("middle");
    widget("leaf");
    let pods = store.find("", "v1", "pods").expect("pods");
    store
        .create(
            &pods,
            Some("default"),
            serde_json::json!({"apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": "under-widget", "ownerReferences": [{
                    "apiVersion": "demo.k9rs.dev/v1", "kind": "Widget", "name": "middle",
                    "uid": middle["metadata"]["uid"]}]},
                "spec": {"containers": [{"name": "c", "image": "busybox"}]}}),
        )
        .expect("pod");
    command(&mut s, "xray deploy default");
    for node in [
        "Deployment/web",
        "─ ▾ ReplicaSet/web-7d9f8b6c5",
        "Pod/web-7d9f8b6c5-abcde",
        "Widget/leaf",
        "Widget/middle",
        "Pod/under-widget",
    ] {
        s.term.expect(node);
    }
    // Enter opens the node's YAML.
    s.term.send("\r");
    s.term.expect("replicas: 2");
}

/// The tree rows take the keys of table rows.
#[test]
fn xray_nodes_take_the_keys_of_table_rows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let seen = tmp.path().join("seen");
    let copy = seen.display().to_string();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let script = editor(home, &format!("cp \"$1\" '{copy}'\n"));
        vec![("EDITOR".into(), script.display().to_string())]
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
    s.term.expect(SHELL_PROMPT.trim_end());
    s.term.send("exit\r");
    s.term.expect("exited");
    s.term.send("l");
    s.term.expect("logs default/web-7d9f8b6c5-abcde");
    back(&mut s, "logs default/web-7d9f8b6c5-abcde");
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
    s.term.send("\r\r\r"); // image, target, profile: the defaults
    s.term.expect(SHELL_PROMPT.trim_end());
    s.term.send("exit\r");
    s.term.expect("exited");
    let (_, pods) = s.api.store().list("", "pods", Some("default"));
    assert!(
        pods.iter()
            .any(|p| p["metadata"]["name"] == "web-7d9f8b6c5-abcde"
                && p["spec"]["ephemeralContainers"].is_array()),
        "{}",
        s.term.screen()
    );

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
fn the_last_applied_diff_is_live_and_names_field_owners() {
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
    back(&mut s, "last-applied-configuration");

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
fn diffs_compare_objects_across_namespaces_and_contexts() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s, "diff cm/app-config default kube-system");
    s.term.expect("LOG_LEVEL: debug");
    s.term.expect("LOG_LEVEL: info");
    s.term.send("q");
    s.term.expect_gone("LOG_LEVEL: info");

    // With one namespace given, the other is the selected row's.
    command(&mut s, "cm -A /app-config");
    s.term
        .wait_until(WAIT, |sc| sc.lines().any(|l| l.contains("│kube-system ")))
        .expect("both config maps");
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
    s.term.expect_gone("app-config kube-system → default");
    command(&mut s, "diff cm/app-config @k9rs-fake-system");
    s.term.expect("@k9rs-fake-system kube-system");
    s.term.expect("no differences");
    s.term.send("q");
    s.term.expect_gone("no differences");

    // A diff of two objects follows both.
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
    s.term.send("q");
    s.term.expect_gone("(deleted; this is its last state)");

    // A context that accepts connections and never answers can be cancelled.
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
    // A notice of the new context can name it before the table is up.
    s.term
        .wait_until(WAIT, |sc| sc.contains("SERVER") && sc.contains("│silent "))
        .expect("the context table");
    s.term.send("q");
    s.term.expect_gone("SERVER");
    command(&mut s, "diff cm/app-config @silent");
    s.term.expect("connecting to @silent");
    s.term.send("\x1b");
    s.term.expect_gone("connecting to @silent");
    // The controller was never waiting for that connection.
    command(&mut s, "deploy");
    s.term.expect("UP-TO-DATE");
}
