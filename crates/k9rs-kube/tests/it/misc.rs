//! Metrics, RBAC and session tests.

#![expect(
    clippy::pedantic,
    reason = "test code: pedantic lints don't fit fixtures and assertions"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use k9rs_core::{Gvr, Quantity};
use k9rs_kube::metrics::MetricsConfig;
use k9rs_kube::{
    AccessCache, ClusterSession, ConnectOptions, Error, Kubeconfigs, MetricsClient, MetricsState,
    MetricsTarget,
};
use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client};
use serde_json::json;

const PODS: &str = "/apis/metrics.k8s.io/v1beta1/pods";

fn pod_metrics() -> serde_json::Value {
    json!({"kind":"PodMetricsList","apiVersion":"metrics.k8s.io/v1beta1","metadata":{},"items":[
        {"metadata":{"name":"p","namespace":"ns"},"timestamp":"2026-12-21T10:00:00Z","window":"15s",
         "containers":[{"name":"c","usage":{"cpu":"250m","memory":"128Mi"}}]}]})
}

#[tokio::test]
async fn missing_or_forbidden_metrics_are_states_not_errors() {
    for (code, state) in [
        (404, MetricsState::Unavailable),
        (503, MetricsState::Unavailable),
        (403, MetricsState::Forbidden),
    ] {
        let (client, handle) = mock_client();
        let server = FakeServer::spawn(handle, move |_| Reply::status(code, "x", "no metrics"));
        let m = MetricsClient::new(client, MetricsConfig::default());
        assert_eq!(m.fetch_pods(Some("ns")).await.unwrap(), None, "{code}");
        assert_eq!(m.fetch_nodes().await.unwrap(), None, "{code}");
        assert_eq!(
            server.requests()[0].path,
            "/apis/metrics.k8s.io/v1beta1/namespaces/ns/pods"
        );
        let mut sub = m.subscribe(MetricsTarget::Nodes);
        sub.rx.changed().await.unwrap();
        assert_eq!(sub.latest(), state, "{code}");
    }
}

#[tokio::test]
async fn metrics_poll_only_while_subscribed() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        assert_eq!(req.path, PODS);
        Reply::ok(pod_metrics())
    });
    let m = MetricsClient::new(
        client,
        MetricsConfig {
            interval: Duration::from_millis(40),
        },
    );
    assert_eq!(m.active_pollers(), 0);
    let mut sub = m.subscribe(MetricsTarget::Pods(None));
    let _second = m.subscribe(MetricsTarget::Pods(None));
    assert_eq!(m.active_pollers(), 1, "shared poller");
    sub.rx.changed().await.unwrap();
    let MetricsState::Pods(pods) = sub.latest() else {
        panic!("{:?}", sub.latest())
    };
    assert_eq!(pods[0].metadata.name, "p");
    let usage = &pods[0].containers[0].usage;
    assert_eq!(Quantity::parse(&usage.cpu).unwrap().as_milli(), 250);
    assert_eq!(
        Quantity::parse(&usage.memory).unwrap().as_bytes(),
        128 * 1024 * 1024
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(server.requests().len() >= 2, "polls repeatedly");
    drop(sub);
    assert_eq!(m.active_pollers(), 1, "one subscriber left");
    drop(_second);
    assert_eq!(m.active_pollers(), 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let n = server.requests().len();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(server.requests().len(), n, "polling stopped");
}

#[tokio::test]
async fn access_reviews_are_cached() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        assert_eq!(
            req.path,
            "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews"
        );
        let body = req.json_body().unwrap();
        let verb = body["spec"]["resourceAttributes"]["verb"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut out = body;
        out["status"] = json!({"allowed": verb != "delete"});
        Reply::Json(201, out)
    });
    let cache = AccessCache::new(client);
    let pods = Gvr::pods();
    assert!(cache.can_i("list", &pods, Some("ns")).await);
    assert!(cache.can_i("list", &pods, Some("ns")).await);
    assert_eq!(server.requests().len(), 1, "second answer from cache");
    assert!(!cache.can_i("delete", &pods, Some("ns")).await);
    assert!(
        cache.can_i("list", &pods, None).await,
        "different namespace is a different key"
    );
    assert_eq!(server.requests().len(), 3);
    let sent = server.requests()[0].json_body().unwrap();
    assert_eq!(sent["spec"]["resourceAttributes"]["resource"], "pods");
    assert_eq!(sent["spec"]["resourceAttributes"]["namespace"], "ns");
    assert_eq!(sent["spec"]["resourceAttributes"]["verb"], "list");
    assert_eq!(sent["spec"]["resourceAttributes"]["group"], "");
    assert_eq!(sent["spec"]["resourceAttributes"]["version"], "v1");
    cache.invalidate_all();
    assert!(cache.can_i("list", &pods, Some("ns")).await);
    assert_eq!(server.requests().len(), 4);
    // A subresource is reviewed as resource plus subresource.
    let exec = Gvr::pods().with_resource("pods/exec");
    cache.can_i("create", &exec, Some("ns")).await;
    let sent = server.requests()[4].json_body().unwrap();
    assert_eq!(sent["spec"]["resourceAttributes"]["resource"], "pods");
    assert_eq!(sent["spec"]["resourceAttributes"]["subresource"], "exec");
}

#[tokio::test]
async fn access_cache_expires_and_fails_open() {
    let (client, handle) = mock_client();
    let n = Arc::new(Mutex::new(0));
    let n2 = Arc::clone(&n);
    let _s = FakeServer::spawn(handle, move |req| {
        let mut c = n2.lock().unwrap();
        *c += 1;
        if *c == 3 {
            return Reply::status(500, "InternalError", "boom");
        }
        let mut out = req.json_body().unwrap();
        out["status"] = json!({"allowed": false});
        Reply::Json(201, out)
    });
    let cache = AccessCache::with_ttl(client, Duration::from_millis(30));
    assert!(!cache.can_i("get", &Gvr::secrets(), None).await);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !cache.can_i("get", &Gvr::secrets(), None).await,
        "refreshed after ttl"
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        cache.can_i("get", &Gvr::secrets(), None).await,
        "error → fail open"
    );
}

#[tokio::test]
async fn probed_session_reports_version_and_times_out() {
    let (client, handle) = mock_client();
    let _s = FakeServer::spawn(handle, |req| {
        assert_eq!(req.path, "/version");
        Reply::ok(
            json!({"major":"1","minor":"30","gitVersion":"v1.30.2","gitCommit":"x","gitTreeState":"clean",
            "buildDate":"2026-01-01T00:00:00Z","goVersion":"go1.22","compiler":"gc","platform":"linux/amd64"}),
        )
    });
    let s = ClusterSession::from_client_probed(client, &ConnectOptions::default())
        .await
        .unwrap();
    assert_eq!(s.server_version().unwrap().git_version, "v1.30.2");
    assert_eq!(s.default_namespace(), "default");

    // A server that never answers does not hang the probe.
    let (client, handle) = mock_client();
    let _s = FakeServer::spawn(handle, |_| Reply::Hang);
    let opts = ConnectOptions {
        timeout: Duration::from_millis(100),
        ..ConnectOptions::default()
    };
    let err = ClusterSession::from_client_probed(client, &opts)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::Timeout { .. }), "{err}");
}

#[tokio::test]
async fn connect_validates_context_and_times_out_on_dead_server() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(
        &path,
        "apiVersion: v1\nkind: Config\ncurrent-context: dead\n\
         clusters:\n- name: c\n  cluster:\n    server: http://127.0.0.1:1\n\
         users:\n- name: u\n  user:\n    token: t\n\
         contexts:\n- name: dead\n  context:\n    cluster: c\n    user: u\n    namespace: team\n",
    )
    .unwrap();
    let kc = Kubeconfigs::load(&[&path]).unwrap();
    let opts = ConnectOptions {
        timeout: Duration::from_millis(800),
        ..ConnectOptions::default()
    };
    let err = ClusterSession::connect_with(&kc, Some("nope"), &opts)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::ContextNotFound(_)), "{err}");
    let started = std::time::Instant::now();
    let err = ClusterSession::connect_with(&kc, None, &opts)
        .await
        .err()
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "bounded by the timeout"
    );
    assert!(
        matches!(err, Error::Connect(_) | Error::Timeout { .. }),
        "{err}"
    );
    let empty = Kubeconfigs::default();
    assert!(matches!(
        ClusterSession::connect(&empty, None).await.err().unwrap(),
        Error::NoContext
    ));
}

#[tokio::test]
async fn a_failing_watch_reports_reconnecting() {
    use k9rs_core::{ConnState, Scope, WatchEvent};
    let (client, handle) = mock_client();
    let _s = FakeServer::spawn(handle, |_| Reply::status(500, "InternalError", "boom"));
    let session = ClusterSession::from_client(client);
    let mut sub = session
        .reflectors()
        .subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    assert_eq!(
        sub.recv().await,
        Some(WatchEvent::Status(ConnState::Connecting))
    );
    assert_eq!(
        sub.recv().await,
        Some(WatchEvent::Status(ConnState::Reconnecting { attempt: 1 }))
    );
}

#[tokio::test]
async fn a_new_metrics_interval_reaches_a_running_poll() {
    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, |_| Reply::ok(pod_metrics()));
    // So slow that only a new interval brings a second answer.
    let m = MetricsClient::new(
        client,
        MetricsConfig {
            interval: Duration::from_secs(3600),
        },
    );
    let mut sub = m.subscribe(MetricsTarget::Pods(None));
    sub.rx.changed().await.unwrap();
    m.set_interval(Duration::from_millis(20));
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(5), sub.rx.changed())
            .await
            .expect("polled")
            .unwrap();
    }
}

#[tokio::test]
async fn a_server_table_is_listed_in_pages() {
    let (client, handle) = k9rs_testkit::fake_api::mock_client();
    let server = k9rs_testkit::fake_api::FakeServer::spawn(handle, |req| {
        let (row, next) = match req.query_param("continue") {
            None => ("one", "page2"),
            Some(_) => ("two", ""),
        };
        k9rs_testkit::fake_api::Reply::ok(serde_json::json!({
            "kind":"Table","apiVersion":"meta.k8s.io/v1","metadata":{"continue":next},
            "columnDefinitions":[],"rows":[{"cells":[row]}]}))
    });
    let table = k9rs_kube::fetch::fetch_table(&client, &k9rs_core::Gvr::pods(), None, None, None)
        .await
        .expect("table");
    let cells: Vec<_> = table["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| r["cells"][0].as_str().expect("cell"))
        .collect();
    assert_eq!(cells, ["one", "two"]);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].query_param("limit"), Some("500"));
}
