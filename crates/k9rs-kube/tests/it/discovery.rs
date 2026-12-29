//! Discovery, resolver, cache and change-watch tests.

#![expect(
    clippy::pedantic,
    clippy::too_many_arguments,
    reason = "test code: pedantic lints don't fit fixtures; setup helpers take many arguments"
)]

use std::sync::Mutex;
use std::time::Duration;

use k9rs_core::{Gvr, WatchEvent};
use k9rs_kube::{Discovery, DiscoveryChanged, ReflectorConfig, ReflectorManager};
use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client, watch_event};
use serde_json::{Value, json};

fn res(
    resource: &str,
    kind: &str,
    group: &str,
    ver: &str,
    ns: bool,
    singular: &str,
    short: &[&str],
    cats: &[&str],
) -> Value {
    json!({"resource":resource,"responseKind":{"group":group,"version":ver,"kind":kind},
        "scope": if ns {"Namespaced"} else {"Cluster"}, "singularResource":singular,
        "verbs":["get","list","watch"],"shortNames":short,"categories":cats})
}

fn group(name: Option<&str>, versions: Vec<(&str, Vec<Value>)>) -> Value {
    let versions: Vec<Value> = versions
        .into_iter()
        .map(|(v, r)| json!({"version":v,"resources":r,"freshness":"Current"}))
        .collect();
    match name {
        Some(n) => json!({"metadata":{"name":n},"versions":versions}),
        None => json!({"versions":versions}),
    }
}

fn agg(items: Vec<Value>) -> Value {
    json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},"items":items})
}

fn aggregated_server(handle: k9rs_testkit::fake_api::Handle) -> FakeServer {
    FakeServer::spawn(handle, |req| match req.path.as_str() {
        "/api" => Reply::ok(agg(vec![group(
            None,
            vec![(
                "v1",
                vec![
                    res("pods", "Pod", "", "v1", true, "pod", &["po"], &["all"]),
                    res("events", "Event", "", "v1", true, "event", &["ev"], &[]),
                    res("nodes", "Node", "", "v1", false, "node", &["no"], &[]),
                ],
            )],
        )])),
        "/apis" => Reply::ok(agg(vec![
            group(
                Some("apps"),
                vec![(
                    "v1",
                    vec![res(
                        "deployments",
                        "Deployment",
                        "apps",
                        "v1",
                        true,
                        "deployment",
                        &["deploy"],
                        &["all"],
                    )],
                )],
            ),
            group(
                Some("events.k8s.io"),
                vec![(
                    "v1",
                    vec![res(
                        "events",
                        "Event",
                        "events.k8s.io",
                        "v1",
                        true,
                        "event",
                        &["ev"],
                        &[],
                    )],
                )],
            ),
            group(
                Some("networking.k8s.io"),
                vec![(
                    "v1",
                    vec![res(
                        "ingresses",
                        "Ingress",
                        "networking.k8s.io",
                        "v1",
                        true,
                        "ingress",
                        &["ing"],
                        &[],
                    )],
                )],
            ),
            group(
                Some("extensions"),
                vec![(
                    "v1beta1",
                    vec![res(
                        "ingresses",
                        "Ingress",
                        "extensions",
                        "v1beta1",
                        true,
                        "ingress",
                        &["ing"],
                        &[],
                    )],
                )],
            ),
            group(
                Some("example.com"),
                vec![
                    (
                        "v1",
                        vec![res(
                            "widgets",
                            "Widget",
                            "example.com",
                            "v1",
                            true,
                            "widget",
                            &["wg"],
                            &[],
                        )],
                    ),
                    (
                        "v1beta1",
                        vec![res(
                            "widgets",
                            "Widget",
                            "example.com",
                            "v1beta1",
                            true,
                            "widget",
                            &["wg"],
                            &[],
                        )],
                    ),
                ],
            ),
        ])),
        p => panic!("unexpected {p}"),
    })
}

#[tokio::test]
async fn aggregated_discovery_and_resolver() {
    let (client, handle) = mock_client();
    let server = aggregated_server(handle);
    let d = Discovery::fetch(&client).await.unwrap();
    assert_eq!(server.requests().len(), 2, "aggregated: two requests");
    assert!(
        server.requests()[0]
            .accept
            .as_deref()
            .unwrap()
            .contains("APIGroupDiscoveryList")
    );

    let pods = Gvr::pods();
    for alias in ["po", "pods", "pod", "Pod", "PODS"] {
        assert_eq!(d.resolve(alias), Some(pods.clone()), "{alias}");
    }
    assert_eq!(d.resolve("deploy"), Some(Gvr::deployments()));
    assert_eq!(d.resolve("deployments.apps"), Some(Gvr::deployments()));
    assert_eq!(d.resolve("Deployment.apps"), Some(Gvr::deployments()));
    assert_eq!(d.resolve("apps/v1/deployments"), Some(Gvr::deployments()));
    assert_eq!(d.resolve("apps/v9/deployments"), None);
    assert_eq!(d.resolve("nope"), None);
    // Conflicts: core wins over events.k8s.io; networking over extensions;
    // preferred version over older.
    assert_eq!(d.resolve("events"), Some(Gvr::events()));
    assert_eq!(d.resolve("ev"), Some(Gvr::events()));
    assert_eq!(
        d.resolve("events.events.k8s.io"),
        Some(Gvr::new("events.k8s.io", "v1", "events"))
    );
    assert_eq!(
        d.resolve("ing"),
        Some(Gvr::new("networking.k8s.io", "v1", "ingresses"))
    );
    assert_eq!(
        d.resolve("wg"),
        Some(Gvr::new("example.com", "v1", "widgets"))
    );
    assert_eq!(
        d.resolve("widget.example.com"),
        Some(Gvr::new("example.com", "v1", "widgets"))
    );

    let info = d.get(&pods).unwrap();
    assert_eq!(info.kind, "Pod");
    assert!(info.namespaced && info.preferred);
    assert_eq!(info.short_names, ["po"]);
    assert_eq!(info.categories, ["all"]);
    assert!(!d.get(&Gvr::nodes()).unwrap().namespaced);
    assert!(
        !d.get(&Gvr::new("example.com", "v1beta1", "widgets"))
            .unwrap()
            .preferred
    );
}

#[tokio::test]
async fn cache_is_used_within_ttl() {
    let dir = tempfile::tempdir().unwrap();
    let (client, handle) = mock_client();
    let server = aggregated_server(handle);
    let ttl = Duration::from_secs(60);
    let a = Discovery::load_or_fetch(&client, dir.path(), "ctx/prod:1", ttl)
        .await
        .unwrap();
    assert_eq!(server.count_path("/api"), 1);
    let b = Discovery::load_or_fetch(&client, dir.path(), "ctx/prod:1", ttl)
        .await
        .unwrap();
    assert_eq!(
        server.count_path("/api"),
        1,
        "second call served from cache"
    );
    assert_eq!(a.len(), b.len());
    assert_eq!(b.resolve("deploy"), Some(Gvr::deployments()));
    // Other cluster key → separate cache file → refetch.
    Discovery::load_or_fetch(&client, dir.path(), "other", ttl)
        .await
        .unwrap();
    assert_eq!(server.count_path("/api"), 2);
    // Expired TTL → refetch.
    tokio::time::sleep(Duration::from_millis(20)).await;
    Discovery::load_or_fetch(&client, dir.path(), "other", Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(server.count_path("/api"), 3);
}

#[tokio::test]
async fn falls_back_to_classic_discovery_and_refreshes_a_group() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| match req.path.as_str() {
        "/api" => Reply::ok(json!({"kind":"APIVersions","versions":["v1"]})),
        "/apis" => Reply::ok(json!({"kind":"APIGroupList","groups":[
            {"name":"apps","versions":[{"groupVersion":"apps/v1","version":"v1"}],"preferredVersion":{"groupVersion":"apps/v1","version":"v1"}}]})),
        "/api/v1" => Reply::ok(
            json!({"kind":"APIResourceList","groupVersion":"v1","resources":[
            {"name":"pods","singularName":"pod","namespaced":true,"kind":"Pod","verbs":["list","watch"],"shortNames":["po"]},
            {"name":"pods/log","singularName":"","namespaced":true,"kind":"Pod","verbs":["get"]}]}),
        ),
        "/apis/apps/v1" => Reply::ok(
            json!({"kind":"APIResourceList","groupVersion":"apps/v1","resources":[
            {"name":"deployments","singularName":"deployment","namespaced":true,"kind":"Deployment","verbs":["list","watch"],"shortNames":["deploy"]}]}),
        ),
        p => panic!("unexpected {p}"),
    });
    let mut d = Discovery::fetch(&client).await.unwrap();
    assert_eq!(d.len(), 2, "subresources are skipped");
    assert_eq!(d.resolve("po"), Some(Gvr::pods()));
    assert_eq!(d.resolve("deploy"), Some(Gvr::deployments()));
    let before = server.requests().len();
    d.refresh_group(&client, "apps").await.unwrap();
    assert_eq!(
        server.requests().len() - before,
        2,
        "only /apis and /apis/apps/v1"
    );
    assert_eq!(d.len(), 2);
}

#[tokio::test]
async fn watches_crds_and_apiservices() {
    let (client, handle) = mock_client();
    let crd = |name: &str, generation: i64, rv: &str| {
        json!({"apiVersion":"apiextensions.k8s.io/v1","kind":"CustomResourceDefinition",
            "metadata":{"name":name,"generation":generation,"resourceVersion":rv}})
    };
    let _server = FakeServer::spawn(handle, move |req| {
        let crds = req.path == "/apis/apiextensions.k8s.io/v1/customresourcedefinitions";
        match (crds, req.is_watch()) {
            (true, false) => Reply::list(vec![crd("a.example.com", 1, "1")], "2"),
            (true, true) => {
                // Only the first watch carries events; later reconnects hang.
                if req.query_param("resourceVersion") == Some("2") {
                    Reply::Watch(vec![
                        watch_event("MODIFIED", crd("a.example.com", 1, "3")), // status churn
                        watch_event("MODIFIED", crd("a.example.com", 2, "4")),
                        watch_event("ADDED", crd("widgets.foo.io", 1, "5")),
                        watch_event("DELETED", crd("old.gone.dev", 1, "6")),
                    ])
                } else {
                    Reply::Hang
                }
            }
            (false, false) => Reply::list(vec![], "1"),
            (false, true) => Reply::Hang,
        }
    });
    let mgr = ReflectorManager::new(client, ReflectorConfig::default());
    let mut w = Discovery::watch_changes(&mgr);
    let mut got = Vec::new();
    for _ in 0..3 {
        let c = tokio::time::timeout(Duration::from_secs(5), w.rx.recv())
            .await
            .unwrap()
            .unwrap();
        got.push(c);
    }
    assert_eq!(
        got,
        [
            DiscoveryChanged("example.com".into()),
            DiscoveryChanged("foo.io".into()),
            DiscoveryChanged("gone.dev".into()),
        ]
    );
    assert_eq!(mgr.watch_count(), 2);
    drop(w);
    // Subscriptions are released with the watcher.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(mgr.subscriber_count(), 0);
    let _ = WatchEvent::Init;
}

#[tokio::test]
async fn a_relist_reports_what_changed_while_the_watch_was_down() {
    let (client, handle) = mock_client();
    let crd = |name: &str| {
        json!({"apiVersion":"apiextensions.k8s.io/v1","kind":"CustomResourceDefinition",
            "metadata":{"name":name,"generation":1,"resourceVersion":"1"}})
    };
    let lists = Mutex::new(0);
    let _server = FakeServer::spawn(handle, move |req| {
        let crds = req.path == "/apis/apiextensions.k8s.io/v1/customresourcedefinitions";
        match (crds, req.is_watch()) {
            (true, false) => {
                let mut n = lists.lock().unwrap();
                *n += 1;
                let second = if *n == 1 {
                    "old.gone.dev"
                } else {
                    "widgets.foo.io"
                };
                Reply::list(vec![crd("a.example.com"), crd(second)], &n.to_string())
            }
            // `410 Gone`: the watcher lists again.
            (true, true) if req.query_param("resourceVersion") == Some("1") => {
                Reply::Watch(vec![watch_event(
                    "ERROR",
                    json!({"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure",
                        "message":"too old","reason":"Expired","code":410}),
                )])
            }
            (false, false) => Reply::list(vec![], "1"),
            _ => Reply::Hang,
        }
    });
    let mgr = ReflectorManager::new(client, ReflectorConfig::default());
    let mut w = Discovery::watch_changes(&mgr);
    let mut got = Vec::new();
    for _ in 0..2 {
        let c = tokio::time::timeout(Duration::from_secs(5), w.rx.recv()).await;
        got.push(c.expect("reported").expect("open"));
    }
    assert_eq!(
        got,
        [
            DiscoveryChanged("foo.io".into()),
            DiscoveryChanged("gone.dev".into()),
        ]
    );
}
