//! RBAC-restricted access (skipped unless `K9RS_E2E_KUBECONFIG` is set).
//!
//! Uses a `TokenRequest` for the fixture `ServiceAccount` `restricted`, which may read pods in
//! `k9rs-e2e` only. Current `k9rs-kube` behaviour, asserted here and expected to improve:
//! a forbidden list is *not* surfaced as a distinct error; the watcher retries with backoff, so
//! the subscription reports `Reconnecting` and never completes its initial list.
//! TODO(phase-2): when `k9rs-kube` reports a Forbidden state, assert it instead.

use k8s_openapi::api::authentication::v1::{TokenRequest, TokenRequestSpec};
use k8s_openapi::api::core::v1::ServiceAccount;
use k9rs_core::{Gvr, Scope};
use k9rs_e2e::{
    E2E_ENV, NS, TIMEOUT, client_from_file, e2e_client, initial_snapshot, kubeconfig_path,
};
use k9rs_kube::ClusterSession;
use kube::api::{Api, PostParams};
use std::time::Duration;

async fn restricted_session() -> Option<ClusterSession> {
    let admin = e2e_client().await?;
    let api: Api<ServiceAccount> = Api::namespaced(admin, NS);
    let req = TokenRequest {
        spec: Some(TokenRequestSpec {
            audiences: None,
            expiration_seconds: Some(600),
            ..TokenRequestSpec::default()
        }),
        ..TokenRequest::default()
    };
    let resp = api
        .create_token_request("restricted", &PostParams::default(), &req)
        .await
        .expect("TokenRequest for ServiceAccount `restricted` (fixture 50-rbac.yaml applied?)");
    let token = resp
        .status
        .and_then(|s| s.token)
        .expect("TokenRequest status.token");
    let path = kubeconfig_path(E2E_ENV)?;
    let client = client_from_file(&path, Some(&token))
        .await
        .expect("token client");
    Some(ClusterSession::from_client(client))
}

#[tokio::test]
async fn namespaced_watch_works_with_restricted_token() {
    let Some(session) = restricted_session().await else {
        return;
    };
    let mut sub = session.subscribe(&Gvr::core("v1", "pods"), &Scope::Namespace(NS.into()));
    let snap = initial_snapshot(&mut sub, TIMEOUT)
        .await
        .expect("namespaced list allowed");
    assert!(
        !snap.objects.is_empty(),
        "restricted SA should see fixture pods"
    );
}

#[tokio::test]
async fn cluster_wide_watch_degrades_with_restricted_token() {
    let Some(session) = restricted_session().await else {
        return;
    };
    let mut sub = session.subscribe(&Gvr::core("v1", "pods"), &Scope::AllNamespaces);
    let res = initial_snapshot(&mut sub, Duration::from_secs(15)).await;
    let err = res.expect_err("cluster-wide pod list must be forbidden for the restricted SA");
    assert!(
        err.contains("Reconnecting"),
        "expected the subscription to report Reconnecting, got: {err}"
    );
}
