//! Pod watch behaviour against a real cluster (skipped unless `K9RS_E2E_KUBECONFIG` is set).

use k8s_openapi::api::core::v1::Pod;
use k9rs_core::{Gvr, Scope, WatchEvent};
use k9rs_e2e::{NS, TIMEOUT, e2e_client, initial_snapshot, name_of, next_matching};
use k9rs_kube::ClusterSession;
use kube::api::{Api, DeleteParams, PostParams};
use serde_json::json;

fn pods() -> Gvr {
    Gvr::core("v1", "pods")
}

#[tokio::test]
async fn initial_snapshot_has_fixture_pods() {
    let Some(client) = e2e_client().await else {
        return;
    };
    let session = ClusterSession::from_client(client);
    let mut sub = session
        .reflectors()
        .subscribe(&pods(), &Scope::Namespace(NS.into()));
    let snap = initial_snapshot(&mut sub, TIMEOUT)
        .await
        .expect("initial list");
    let names = snap.names();
    let web = names.iter().filter(|n| n.starts_with("web-")).count();
    assert_eq!(web, 2, "expected 2 deployment pods `web-*`, got {names:?}");
    assert!(
        names.iter().any(|n| n == "crashloop"),
        "expected pod `crashloop` in {names:?}"
    );
}

#[tokio::test]
async fn apply_and_delete_events_are_observed() {
    let Some(client) = e2e_client().await else {
        return;
    };
    let session = ClusterSession::from_client(client.clone());
    let mut sub = session
        .reflectors()
        .subscribe(&pods(), &Scope::Namespace(NS.into()));
    initial_snapshot(&mut sub, TIMEOUT)
        .await
        .expect("initial list");

    let api: Api<Pod> = Api::namespaced(client, NS);
    let name = format!("probe-{}", std::process::id());
    let pod: Pod = serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name},
        "spec": {"terminationGracePeriodSeconds": 0, "containers": [
            {"name": "pause", "image": "registry.k8s.io/pause:3.10"}]}
    }))
    .expect("pod literal");
    api.create(&PostParams::default(), &pod)
        .await
        .expect("create pod");

    let wanted = name.clone();
    next_matching(
        &mut sub,
        TIMEOUT,
        "Apply for the probe pod",
        |ev| matches!(ev, WatchEvent::Apply(o) if name_of(o) == Some(wanted.as_str())),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    api.delete(&name, &DeleteParams::default().grace_period(0))
        .await
        .expect("delete pod");
    let wanted = name.clone();
    next_matching(
        &mut sub,
        TIMEOUT,
        "Delete for the probe pod",
        |ev| matches!(ev, WatchEvent::Delete(o) if name_of(o) == Some(wanted.as_str())),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
}
