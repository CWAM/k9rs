//! HTTP-level tests of the fake API server using a minimal hand-rolled client.

use k9rs_fakeapi::{FakeApi, Options};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn call(
    api: &FakeApi,
    method: &str,
    path: &str,
    accept: &str,
    ctype: &str,
    body: &str,
) -> (u16, String) {
    let mut s = TcpStream::connect(api.addr()).await.expect("connect");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nAccept: {accept}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.expect("read");
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let code = head
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    // Undo chunked transfer encoding when present.
    let body = if head.to_lowercase().contains("transfer-encoding: chunked") {
        dechunk(body)
    } else {
        body.to_owned()
    };
    (code, body)
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((len, rest)) = s.split_once("\r\n") {
        let n = usize::from_str_radix(len.trim(), 16).unwrap_or(0);
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

async fn get_json(api: &FakeApi, path: &str) -> (u16, Value) {
    let (c, b) = call(api, "GET", path, "application/json", "", "").await;
    (c, serde_json::from_str(&b).unwrap_or(Value::Null))
}

async fn start() -> FakeApi {
    FakeApi::start(Options::default()).await.expect("start").1
}

#[tokio::test]
async fn classic_and_aggregated_discovery() {
    let api = start().await;
    let (_, v) = get_json(&api, "/api").await;
    assert_eq!(v["versions"][0], "v1");
    let (_, v) = get_json(&api, "/apis").await;
    let groups: Vec<&str> = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|g| g["name"].as_str())
        .collect();
    assert!(
        groups.contains(&"apps") && groups.contains(&"demo.k9rs.dev"),
        "{groups:?}"
    );
    let (_, v) = get_json(&api, "/apis/demo.k9rs.dev/v1").await;
    assert_eq!(v["resources"][0]["kind"], "Widget");

    let agg =
        "application/json;g=apidiscovery.k8s.io;v=v2;as=APIGroupDiscoveryList,application/json";
    let (c, b) = call(&api, "GET", "/apis", agg, "", "").await;
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(c, 200);
    assert_eq!(v["kind"], "APIGroupDiscoveryList");
    let (_, b) = call(&api, "GET", "/api", agg, "", "").await;
    let v: Value = serde_json::from_str(&b).unwrap();
    assert!(v["items"][0]["versions"][0]["resources"][0]["resource"].is_string());
}

#[tokio::test]
async fn list_filters_by_selectors_and_formats() {
    let api = start().await;
    let (_, v) = get_json(
        &api,
        "/api/v1/namespaces/default/pods?labelSelector=app%3Dweb",
    )
    .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    assert!(
        v["items"][0].get("kind").is_none(),
        "list items carry no kind"
    );
    let (_, v) = get_json(&api, "/api/v1/pods?fieldSelector=metadata.name%3Dcrashloop").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);

    let (_, b) = call(
        &api,
        "GET",
        "/api/v1/namespaces/default/pods",
        "application/json;as=Table;v=v1;g=meta.k8s.io",
        "",
        "",
    )
    .await;
    let t: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(t["kind"], "Table");
    assert_eq!(t["columnDefinitions"][0]["name"], "Name");
    assert!(
        t["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["cells"][2] == "CrashLoopBackOff")
    );

    let (_, b) = call(
        &api,
        "GET",
        "/api/v1/pods",
        "application/json;as=PartialObjectMetadataList;g=meta.k8s.io;v=v1",
        "",
        "",
    )
    .await;
    let l: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(l["kind"], "PartialObjectMetadataList");
    assert!(l["items"][0].get("spec").is_none());
}

#[tokio::test]
async fn create_patch_scale_delete_roundtrip() {
    let api = start().await;
    let cm = json!({"metadata": {"name": "tmp"}, "data": {"a": "1"}}).to_string();
    let (c, _) = call(
        &api,
        "POST",
        "/api/v1/namespaces/default/configmaps",
        "application/json",
        "application/json",
        &cm,
    )
    .await;
    assert_eq!(c, 201);
    let (c, _) = call(
        &api,
        "POST",
        "/api/v1/namespaces/default/configmaps",
        "application/json",
        "application/json",
        &cm,
    )
    .await;
    assert_eq!(c, 409);
    let (c, b) = call(
        &api,
        "PATCH",
        "/api/v1/namespaces/default/configmaps/tmp",
        "application/json",
        "application/merge-patch+json",
        r#"{"data":{"b":"2"}}"#,
    )
    .await;
    assert_eq!(c, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["data"],
        json!({"a": "1", "b": "2"})
    );

    let (c, b) = call(
        &api,
        "PATCH",
        "/apis/apps/v1/namespaces/default/deployments/web/scale",
        "application/json",
        "application/merge-patch+json",
        r#"{"spec":{"replicas":5}}"#,
    )
    .await;
    assert_eq!(c, 200, "{b}");
    let (_, d) = get_json(&api, "/apis/apps/v1/namespaces/default/deployments/web").await;
    assert_eq!(d["spec"]["replicas"], 5);

    let (c, _) = call(
        &api,
        "DELETE",
        "/api/v1/namespaces/default/configmaps/tmp",
        "application/json",
        "",
        "",
    )
    .await;
    assert_eq!(c, 200);
    assert_eq!(
        get_json(&api, "/api/v1/namespaces/default/configmaps/tmp")
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn deleting_a_deployment_cascades_to_pods() {
    let api = start().await;
    call(
        &api,
        "DELETE",
        "/apis/apps/v1/namespaces/default/deployments/web",
        "application/json",
        "",
        "",
    )
    .await;
    let (_, v) = get_json(
        &api,
        "/api/v1/namespaces/default/pods?labelSelector=app%3Dweb",
    )
    .await;
    assert!(v["items"].as_array().unwrap().is_empty(), "{v}");
}

#[tokio::test]
async fn watch_replays_then_follows_and_reports_gone() {
    let api = start().await;
    let rv = api.store().rv();
    let pods = api.store().find("", "v1", "pods").unwrap();
    api.store()
        .create(
            &pods,
            Some("default"),
            json!({"metadata": {"name": "w1"}, "spec": {"containers": []}}),
        )
        .unwrap();
    let (_, body) = call(
        &api,
        "GET",
        &format!(
            "/api/v1/namespaces/default/pods?watch=true&timeoutSeconds=1&resourceVersion={rv}"
        ),
        "application/json",
        "",
        "",
    )
    .await;
    let first: Value = serde_json::from_str(body.lines().next().unwrap()).unwrap();
    assert_eq!(first["type"], "ADDED");
    assert_eq!(first["object"]["metadata"]["name"], "w1");

    let (_, body) = call(
        &api,
        "GET",
        "/api/v1/pods?watch=true&timeoutSeconds=1&resourceVersion=5",
        "application/json",
        "",
        "",
    )
    .await;
    assert!(body.contains("\"code\":410"), "{body}");

    // Streaming list: initial events followed by a bookmark carrying the end annotation.
    let (_, body) = call(&api, "GET", "/api/v1/namespaces/kube-system/pods?watch=true&timeoutSeconds=1&sendInitialEvents=true&allowWatchBookmarks=true&resourceVersionMatch=NotOlderThan", "application/json", "", "").await;
    assert!(body.contains("initial-events-end"), "{body}");
}

#[tokio::test]
async fn access_reviews_and_deny_flag() {
    let (_, api) = FakeApi::start(Options {
        deny: vec!["delete".into()],
        ..Options::default()
    })
    .await
    .unwrap();
    let ssar =
        json!({"spec": {"resourceAttributes": {"verb": "delete", "resource": "pods"}}}).to_string();
    let (c, b) = call(
        &api,
        "POST",
        "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews",
        "application/json",
        "application/json",
        &ssar,
    )
    .await;
    assert_eq!(c, 201);
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["status"]["allowed"],
        false
    );
    let (c, _) = call(
        &api,
        "DELETE",
        "/api/v1/namespaces/default/pods/db-0",
        "application/json",
        "",
        "",
    )
    .await;
    assert_eq!(c, 403);
    let get = json!({"spec": {"resourceAttributes": {"verb": "get"}}}).to_string();
    let (_, b) = call(
        &api,
        "POST",
        "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews",
        "application/json",
        "application/json",
        &get,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["status"]["allowed"],
        true
    );
}

#[tokio::test]
async fn logs_and_metrics() {
    let api = start().await;
    let (c, b) = call(
        &api,
        "GET",
        "/api/v1/namespaces/default/pods/db-0/log?tailLines=5&timestamps=true",
        "*/*",
        "",
        "",
    )
    .await;
    assert_eq!(c, 200);
    assert_eq!(b.lines().count(), 5);
    let (_, v) = get_json(&api, "/apis/metrics.k8s.io/v1beta1/namespaces/default/pods").await;
    assert_eq!(v["kind"], "PodMetricsList");
    assert!(!v["items"].as_array().unwrap().is_empty());
    let (_, v) = get_json(&api, "/apis/metrics.k8s.io/v1beta1/nodes").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn synthetic_pods() {
    let (_, api) = FakeApi::start(Options {
        pods: 250,
        ..Options::default()
    })
    .await
    .unwrap();
    let (_, v) = get_json(&api, "/api/v1/pods?labelSelector=tier%3Dload").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 250);
}

/// `(type, name)` of each event line of a watch response.
fn events(body: &str) -> Vec<(String, String)> {
    body.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|e| {
            let name = e["object"]["metadata"]["name"].as_str().unwrap_or_default();
            (
                e["type"].as_str().unwrap_or_default().to_owned(),
                name.to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn an_object_leaving_or_entering_the_selector_is_deleted_or_added() {
    let api = start().await;
    let pods = api.store().find("", "v1", "pods").expect("pods");
    let relabel = |app: &'static str| {
        api.store()
            .update(&pods, Some("default"), "crashloop", |p| {
                p["metadata"]["labels"]["tier"] = app.into();
                Ok(())
            })
            .expect("update");
    };
    let rv = api.store().rv();
    for tier in ["a", "a", "b", "b", "a"] {
        relabel(tier);
    }
    let path = format!(
        "/api/v1/namespaces/default/pods?watch=true&timeoutSeconds=1&resourceVersion={rv}&labelSelector=tier%3Da"
    );
    let (_, body) = call(&api, "GET", &path, "application/json", "", "").await;
    let kinds: Vec<String> = events(&body).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["ADDED", "MODIFIED", "DELETED", "ADDED"], "{body}");
}

#[tokio::test]
async fn lists_with_selectors_are_paged_over_the_matching_objects() {
    let api = start().await;
    let (_, all) = get_json(&api, "/api/v1/pods?labelSelector=app%3Dweb").await;
    let total = all["items"].as_array().expect("items").len();
    assert!(total >= 2, "{all}");
    let mut seen = 0;
    let mut next = String::new();
    loop {
        let path = format!("/api/v1/pods?labelSelector=app%3Dweb&limit=1&continue={next}");
        let (_, page) = get_json(&api, &path).await;
        let items = page["items"].as_array().expect("items");
        assert_eq!(items.len(), 1, "a page is full until the last: {page}");
        seen += items.len();
        match page["metadata"]["continue"].as_str() {
            Some(t) if !t.is_empty() => next = t.to_owned(),
            _ => break,
        }
    }
    assert_eq!(seen, total);
}

#[tokio::test]
async fn controllers_recreate_a_deleted_replicaset_pod() {
    let opts = Options {
        controllers: true,
        ..Options::default()
    };
    let api = FakeApi::start(opts).await.expect("start").1;
    let web = || async {
        let (_, list) = get_json(
            &api,
            "/api/v1/namespaces/default/pods?labelSelector=app%3Dweb",
        )
        .await;
        list["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|p| {
                p["metadata"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    };
    let before = web().await;
    let victim = before.first().expect("a web pod").clone();
    let path = format!("/api/v1/namespaces/default/pods/{victim}");
    call(&api, "DELETE", &path, "application/json", "", "").await;
    for _ in 0..100 {
        let now = web().await;
        if now.len() == before.len() && !now.contains(&victim) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no replacement: {:?}", web().await);
}
