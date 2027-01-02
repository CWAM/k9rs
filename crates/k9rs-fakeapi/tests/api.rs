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

    // Deleting a deployment takes its pods with it.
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

/// A merge patch of `path`: the status code and the object returned.
async fn merge_patch(api: &FakeApi, path: &str, body: &str) -> (u16, Value) {
    let (c, b) = call(
        api,
        "PATCH",
        path,
        "application/json",
        "application/merge-patch+json",
        body,
    )
    .await;
    (c, serde_json::from_str(&b).unwrap_or(Value::Null))
}

/// What the Flux and Argo CD actions rely on (ADR-0012): the opt-in fixtures load, a
/// merge patch removes keys set to `null`, and a patch pinned to an old
/// `resourceVersion` is a `409`.
#[tokio::test]
async fn gitops_fixtures_merge_patch_nulls_and_resource_version_pins() {
    let api = FakeApi::start(Options {
        extra_fixtures: vec![k9rs_fakeapi::GITOPS_FIXTURES.into()],
        ..Options::default()
    })
    .await
    .expect("start")
    .1;
    let (c, list) = get_json(
        &api,
        "/apis/kustomize.toolkit.fluxcd.io/v1/namespaces/default/kustomizations",
    )
    .await;
    assert_eq!(c, 200);
    assert_eq!(list["items"].as_array().map(Vec::len), Some(3));
    let path = "/apis/argoproj.io/v1alpha1/namespaces/default/applications/guestbook";
    let (_, app) = get_json(&api, path).await;
    let rv = app["metadata"]["resourceVersion"]
        .as_str()
        .unwrap()
        .to_owned();
    let off = json!({
        "metadata": {"resourceVersion": rv, "annotations": {"k9rs.dev/argocd-automated": "{}"}},
        "spec": {"syncPolicy": {"automated": null}},
    });
    let (c, off) = merge_patch(&api, path, &off.to_string()).await;
    assert_eq!(c, 200, "{off}");
    assert!(off.pointer("/spec/syncPolicy/automated").is_none(), "{off}");
    assert_eq!(
        off["spec"]["syncPolicy"]["syncOptions"],
        json!(["CreateNamespace=true"])
    );
    // The same version again: the object has moved on.
    let sync = json!({"metadata": {"resourceVersion": rv}, "operation": {"sync": {}}});
    let (c, _) = merge_patch(&api, path, &sync.to_string()).await;
    assert_eq!(c, 409);
    let (_, now) = get_json(&api, path).await;
    assert!(
        now.get("operation").is_none(),
        "a refused patch changes nothing"
    );
}
