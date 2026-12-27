//! Custom resources are watchable by their `Gvr` (skipped unless `K9RS_E2E_KUBECONFIG` is set).

use k9rs_core::{Gvr, Scope};
use k9rs_e2e::{NS, TIMEOUT, e2e_client, initial_snapshot};
use k9rs_kube::ClusterSession;

#[tokio::test]
async fn custom_resource_is_listed() {
    let Some(client) = e2e_client().await else {
        return;
    };
    let session = ClusterSession::from_client(client);
    let gvr = Gvr::new("e2e.k9rs.dev", "v1", "widgets");
    let mut sub = session
        .reflectors()
        .subscribe(&gvr, &Scope::Namespace(NS.into()));
    let snap = initial_snapshot(&mut sub, TIMEOUT)
        .await
        .expect("initial list");
    assert_eq!(
        snap.names(),
        ["sprocket"],
        "fixture Widget missing; got {:?}",
        snap.objects
    );
    let size = snap.objects[0]
        .pointer("/spec/size")
        .and_then(serde_json::Value::as_i64);
    assert_eq!(size, Some(3));
}
