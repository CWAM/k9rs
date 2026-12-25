//! RBAC deny rules, partial discovery and kubeconfig reloading against the fake
//! API server.

use k9rs_core::Gvr;
use k9rs_fakeapi::{FakeApi, Options, kubeconfig_for};
use k9rs_kube::{AccessCache, ClusterSession, Discovery, Kubeconfigs};

async fn connect(deny: &[&str]) -> (FakeApi, ClusterSession, Kubeconfigs, tempfile::TempDir) {
    let opts = Options {
        deny: deny.iter().map(|d| (*d).to_owned()).collect(),
        ..Options::default()
    };
    let (_, api) = FakeApi::start(opts).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    api.write_kubeconfig(&path).unwrap();
    let kubeconfigs = Kubeconfigs::load(&[path]).unwrap();
    let session = ClusterSession::connect(&kubeconfigs, None).await.unwrap();
    (api, session, kubeconfigs, dir)
}

#[tokio::test]
async fn deny_rules_can_target_a_resource_and_a_namespace() {
    let (_api, session, _, _dir) = connect(&["list:pods:@cluster", "list:secrets:default"]).await;
    let access = AccessCache::new(session.client().clone());
    let secrets = Gvr::new("", "v1", "secrets");
    assert!(!access.can_i("list", &Gvr::pods(), None).await);
    assert!(access.can_i("list", &Gvr::pods(), Some("default")).await);
    assert!(access.can_i("list", &secrets, None).await);
    assert!(!access.can_i("list", &secrets, Some("default")).await);
    assert!(access.can_i("get", &Gvr::pods(), None).await);
}

#[tokio::test]
async fn a_broken_group_is_reported_and_the_rest_still_works() {
    let (_api, session, _, _dir) = connect(&["discover:batch"]).await;
    let discovery = Discovery::fetch(session.client()).await.unwrap();
    assert_eq!(discovery.failed_groups(), ["batch/v1"]);
    assert!(discovery.resolve("pods").is_some());
    assert!(discovery.resolve("cronjobs").is_none());
}

#[tokio::test]
async fn reloading_sees_new_credentials_and_swaps_them_under_the_client() {
    let (api, session, kubeconfigs, dir) = connect(&[]).await;
    let client = session.client().clone();
    let context = session.context_name().unwrap().to_owned();
    let path = dir.path().join("config");
    std::fs::write(
        &path,
        kubeconfig_for(&api.url()).replace("fake-token", "rotated"),
    )
    .unwrap();
    let new = kubeconfigs.reload().unwrap();
    let (before, after) = (
        kubeconfigs.fingerprint(&context).unwrap(),
        new.fingerprint(&context).unwrap(),
    );
    assert_eq!(before.cluster, after.cluster);
    assert_ne!(before.user, after.user);
    session
        .reload_credentials(&new, &k9rs_kube::ConnectOptions::default())
        .await
        .unwrap();
    // The clone taken before the reload still works.
    assert!(client.apiserver_version().await.is_ok());
}
