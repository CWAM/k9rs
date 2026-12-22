//! One-shot reads the watch machinery does not cover: a single object by name
//! and a server-rendered `Table` (printer columns, used for resources without a
//! descriptor).

use std::fmt::Write as _;

use jiff::Timestamp;
use k9rs_core::Gvr;
use kube::Client;
use serde_json::Value;

use crate::error::{Error, Result};

/// `Accept` header that makes the API server answer a list with a `Table`.
pub const TABLE_ACCEPT: &str = "application/json;as=Table;g=meta.k8s.io;v=v1";

/// Path of the collection of `gvr`, in `namespace` when given (no trailing
/// slash, no query string).
pub fn collection_path(gvr: &Gvr, namespace: Option<&str>) -> String {
    let prefix = if gvr.is_core() {
        format!("/api/{}", gvr.version)
    } else {
        format!("/apis/{}/{}", gvr.group, gvr.version)
    };
    match namespace {
        Some(ns) => format!("{prefix}/namespaces/{ns}/{}", gvr.resource),
        None => format!("{prefix}/{}", gvr.resource),
    }
}

/// Percent-encode a query value (RFC 3986 unreserved characters pass through).
pub fn encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            // Writing to a String cannot fail.
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// GET `uri` (path and query) and return the body as is.
pub(crate) async fn get_text(client: &Client, uri: &str, accept: Option<&str>) -> Result<String> {
    let mut b = http::Request::get(uri);
    if let Some(a) = accept {
        b = b.header(http::header::ACCEPT, a);
    }
    let req = b
        .body(Vec::new())
        .map_err(|e| Error::Connect(kube::Error::HttpError(e)))?;
    Ok(client.request_text(req).await?)
}

/// GET a JSON document from the API server. `path` has no query string;
/// `query` values are percent-encoded here.
///
/// # Errors
/// API errors and unparsable responses.
pub async fn get_json(
    client: &Client,
    path: &str,
    query: &[(&str, &str)],
    accept: Option<&str>,
) -> Result<Value> {
    let mut uri = path.to_owned();
    for (i, (k, v)) in query.iter().enumerate() {
        uri.push(if i == 0 { '?' } else { '&' });
        uri.push_str(k);
        uri.push('=');
        uri.push_str(&encode_query(v));
    }
    let text = get_text(client, &uri, accept).await?;
    serde_json::from_str(&text).map_err(|e| Error::Connect(kube::Error::SerdeError(e)))
}

/// Events whose `involvedObject` matches `kind` and `name` (each optional, so
/// `None, None` lists all), in `namespace` when given, oldest first.
///
/// # Errors
/// API errors and unparsable responses.
pub async fn list_events(
    client: &Client,
    namespace: Option<&str>,
    kind: Option<&str>,
    name: Option<&str>,
) -> Result<Vec<Value>> {
    let selector: Vec<String> = [("name", name), ("kind", kind)]
        .into_iter()
        .filter_map(|(field, v)| Some(format!("involvedObject.{field}={}", v?)))
        .collect();
    let selector = selector.join(",");
    let query: &[(&str, &str)] = if selector.is_empty() {
        &[]
    } else {
        &[("fieldSelector", &selector)]
    };
    let path = collection_path(&Gvr::events(), namespace);
    let mut list = get_json(client, &path, query, None).await?;
    let mut items = match list.get_mut("items").map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    items.sort_by_cached_key(event_time);
    Ok(items)
}

/// When an event last happened, whichever API wrote it.
pub fn event_time(e: &Value) -> Option<Timestamp> {
    [
        "/series/lastObservedTime",
        "/lastTimestamp",
        "/eventTime",
        "/firstTimestamp",
        "/metadata/creationTimestamp",
    ]
    .iter()
    .find_map(|p| e.pointer(p)?.as_str()?.parse().ok())
}

/// GET one object. `namespace` is `None` for cluster-scoped resources.
///
/// # Errors
/// API errors (including 404) and unparsable responses.
pub async fn get_object(
    client: &Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    name: &str,
) -> Result<Value> {
    let uri = format!("{}/{}", collection_path(gvr, namespace), encode_query(name));
    get_json(client, &uri, &[], None).await
}

/// List `gvr` as a server-side `meta.k8s.io/v1 Table` (`includeObject=Metadata`),
/// returned as raw JSON; `k9rs-resources` deserialises it (`ServerTable`).
/// `selector` is a label selector.
///
/// # Errors
/// API errors and unparsable responses.
pub async fn fetch_table(
    client: &Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    selector: Option<&str>,
) -> Result<Value> {
    let mut query = vec![("includeObject", "Metadata")];
    if let Some(sel) = selector.filter(|s| !s.is_empty()) {
        query.push(("labelSelector", sel));
    }
    let path = collection_path(gvr, namespace);
    get_json(client, &path, &query, Some(TABLE_ACCEPT)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            collection_path(&Gvr::pods(), Some("a")),
            "/api/v1/namespaces/a/pods"
        );
        assert_eq!(
            collection_path(&Gvr::deployments(), None),
            "/apis/apps/v1/deployments"
        );
        assert_eq!(collection_path(&Gvr::nodes(), None), "/api/v1/nodes");
    }

    #[test]
    fn query_encoding() {
        assert_eq!(encode_query("a=b,c in (d)"), "a%3Db%2Cc%20in%20%28d%29");
        assert_eq!(encode_query("web-1.x_y~"), "web-1.x_y~");
    }

    #[tokio::test]
    async fn events_are_selected_and_sorted() {
        use k9rs_testkit::fake_api::{self, FakeServer, Reply};
        use serde_json::json;
        let (client, handle) = fake_api::mock_client();
        let server = FakeServer::spawn(handle, |_| {
            Reply::ok(json!({"items": [
                {"reason": "new", "lastTimestamp": null, "eventTime": "2026-01-02T00:00:00Z"},
                {"reason": "old", "lastTimestamp": "2026-01-01T00:00:00Z"}]}))
        });
        let items = list_events(&client, Some("ns"), Some("Pod"), Some("web"))
            .await
            .unwrap();
        assert_eq!(items[0]["reason"], "old");
        assert_eq!(items[1]["reason"], "new");
        list_events(&client, None, None, None).await.unwrap();
        let reqs = server.requests();
        assert_eq!(reqs[0].path, "/api/v1/namespaces/ns/events");
        assert_eq!(
            reqs[0].query_param("fieldSelector"),
            Some("involvedObject.name%3Dweb%2CinvolvedObject.kind%3DPod")
        );
        assert_eq!(reqs[1].path, "/api/v1/events");
        assert_eq!(reqs[1].query, "");
    }

    #[tokio::test]
    async fn get_and_table_hit_expected_requests() {
        use k9rs_testkit::fake_api::{self, FakeServer, Reply};
        use serde_json::json;
        let (client, handle) = fake_api::mock_client();
        let server = FakeServer::spawn(handle, |r| {
            if r.query.contains("includeObject") {
                Reply::ok(json!({"columnDefinitions":[],"rows":[]}))
            } else {
                Reply::ok(json!({"metadata":{"name":"web"}}))
            }
        });
        let obj = get_object(&client, &Gvr::pods(), Some("ns"), "web")
            .await
            .unwrap();
        assert_eq!(obj["metadata"]["name"], "web");
        let t = fetch_table(&client, &Gvr::nodes(), None, Some("a=b,c"))
            .await
            .unwrap();
        assert!(t["rows"].is_array());
        let reqs = server.requests();
        assert_eq!(reqs[0].path, "/api/v1/namespaces/ns/pods/web");
        assert_eq!(reqs[1].path, "/api/v1/nodes");
        assert_eq!(reqs[1].query_param("labelSelector"), Some("a%3Db%2Cc"));
        assert_eq!(reqs[1].accept.as_deref(), Some(TABLE_ACCEPT));
    }
}
