//! One-shot reads the watch machinery does not cover: a single object by name
//! and a server-rendered `Table` (printer columns, used for resources without a
//! descriptor).

use std::fmt::Write as _;

pub use k9rs_core::event_time;
use k9rs_core::{Gvr, Related};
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
/// `selector` is a label selector, `fields` a field selector (the server
/// refuses fields it does not index).
///
/// # Errors
/// The list is read in pages of [`TABLE_PAGE`] rows.
///
/// # Errors
/// API errors and unparsable responses.
pub async fn fetch_table(
    client: &Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    selector: Option<&str>,
    fields: Option<&str>,
) -> Result<Value> {
    let mut query = vec![("includeObject", "Metadata")];
    if let Some(sel) = selector.filter(|s| !s.is_empty()) {
        query.push(("labelSelector", sel));
    }
    if let Some(sel) = fields.filter(|s| !s.is_empty()) {
        query.push(("fieldSelector", sel));
    }
    let path = collection_path(gvr, namespace);
    let limit = TABLE_PAGE.to_string();
    query.push(("limit", &limit));
    let mut table = get_json(client, &path, &query, Some(TABLE_ACCEPT)).await?;
    let mut next = continue_token(&table);
    while let Some(token) = next {
        let mut paged = query.clone();
        paged.push(("continue", &token));
        let mut page = get_json(client, &path, &paged, Some(TABLE_ACCEPT)).await?;
        next = continue_token(&page);
        if let (Some(Value::Array(rows)), Some(Value::Array(more))) =
            (table.get_mut("rows"), page.get_mut("rows"))
        {
            rows.append(more);
        }
    }
    Ok(table)
}

/// Rows of one page of a `Table` list, as `kubectl --chunk-size`.
pub const TABLE_PAGE: usize = 500;

fn continue_token(list: &Value) -> Option<String> {
    list.pointer("/metadata/continue")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

/// Everything `describe` shows besides the object `obj` itself: its events
/// (matched by `kind` and name) and, depending on `gvr`, the pods, replica
/// sets, services, endpoint slices, lease, quotas and limit ranges around it.
///
/// Never fails: an event error is reported in [`Related::events_error`], and
/// other data that cannot be read (RBAC, say) is left out.
pub async fn describe_related(
    client: &Client,
    gvr: &Gvr,
    kind: Option<&str>,
    obj: &Value,
) -> Related {
    let (ns, name) = ns_name(obj);
    let mut related = Related::default();
    if let Err(e) = events_into(client, kind, obj, &mut related).await {
        related.events_error = Some(e.to_string());
    }
    match (gvr.group.as_str(), gvr.resource.as_str()) {
        ("", "nodes") => {
            let on_node = format!("spec.nodeName={name}");
            let query = [("fieldSelector", on_node.as_str())];
            related.pods = items(client, &Gvr::pods(), None, &query).await;
            let leases = Gvr::new("coordination.k8s.io", "v1", "leases");
            related.lease = get_object(client, &leases, Some("kube-node-lease"), name)
                .await
                .ok();
        }
        ("apps", "deployments") => {
            let sets = Gvr::new("apps", "v1", "replicasets");
            related.replica_sets = selected(client, &sets, ns, obj).await;
        }
        ("apps", "replicasets" | "statefulsets" | "daemonsets")
        | ("", "replicationcontrollers") => {
            related.pods = selected(client, &Gvr::pods(), ns, obj).await;
        }
        ("networking.k8s.io", "ingresses") => ingress_backends(client, ns, obj, &mut related).await,
        ("", "persistentvolumeclaims") => {
            related.pods = items(client, &Gvr::pods(), ns, &[]).await;
        }
        ("", "services") => {
            let of_service = format!("kubernetes.io/service-name={name}");
            let query = [("labelSelector", of_service.as_str())];
            let slices = Gvr::new("discovery.k8s.io", "v1", "endpointslices");
            related.endpoint_slices = items(client, &slices, ns, &query).await;
        }
        ("", "namespaces") => {
            let quotas = Gvr::core("v1", "resourcequotas");
            let limits = Gvr::core("v1", "limitranges");
            related.quotas = items(client, &quotas, Some(name), &[])
                .await
                .unwrap_or_default();
            related.limit_ranges = items(client, &limits, Some(name), &[])
                .await
                .unwrap_or_default();
        }
        _ => {}
    }
    related
}

// Idea from sofka (https://github.com/nklmilojevic/sofka, src/explain.rs @ 91ad233),
// MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević: the evidence its
// explain view reads. Written anew for k9rs; no code copied.

/// Jobs of a namespace `why_related` reads for a cron job, at most.
pub const WHY_JOBS: usize = 500;

/// The evidence `k9rs_resources::why::diagnose` reads besides `obj` itself:
/// its events and, depending on `gvr`, the pods a workload, job or service
/// selects, the pods of a claim's namespace, a cron job's jobs and a
/// service's endpoint slices.
///
/// Never fails: what cannot be read is left `None`, with the reason in the
/// matching `*_error` field (`"forbidden"` for a `403`), so the diagnosis can
/// say "unknown" instead of "none".
pub async fn why_related(client: &Client, gvr: &Gvr, kind: Option<&str>, obj: &Value) -> Related {
    let (ns, name) = ns_name(obj);
    let mut related = Related::default();
    if let Err(e) = events_into(client, kind, obj, &mut related).await {
        related.events_error = Some(why_not(&e));
    }
    let split = |r: Option<Result<Vec<Value>>>| match r {
        Some(Ok(items)) => (Some(items), None),
        Some(Err(e)) => (None, Some(why_not(&e))),
        None => (None, None),
    };
    match (gvr.group.as_str(), gvr.resource.as_str()) {
        ("apps", "deployments" | "replicasets" | "statefulsets" | "daemonsets")
        | ("", "replicationcontrollers")
        | ("batch", "jobs") => {
            (related.pods, related.pods_error) =
                split(try_selected(client, &Gvr::pods(), ns, obj).await);
        }
        ("", "services") => {
            (related.pods, related.pods_error) =
                split(try_selected(client, &Gvr::pods(), ns, obj).await);
            let of_service = format!("kubernetes.io/service-name={name}");
            let query = [("labelSelector", of_service.as_str())];
            let slices = Gvr::new("discovery.k8s.io", "v1", "endpointslices");
            (related.endpoint_slices, related.endpoint_slices_error) =
                split(Some(try_items(client, &slices, ns, &query).await));
        }
        ("", "persistentvolumeclaims") => {
            let pods = try_items(client, &Gvr::pods(), ns, &[]).await;
            (related.pods, related.pods_error) = split(Some(pods));
        }
        ("batch", "cronjobs") => {
            let limit = WHY_JOBS.to_string();
            let jobs = try_items(client, &Gvr::jobs(), ns, &[("limit", &limit)]).await;
            (related.jobs, related.jobs_error) = split(Some(jobs));
        }
        _ => {}
    }
    related
}

/// `metadata.namespace` and `metadata.name` of `obj`.
fn ns_name(obj: &Value) -> (Option<&str>, &str) {
    let meta = |k: &str| {
        obj.pointer(&format!("/metadata/{k}"))
            .and_then(Value::as_str)
    };
    (meta("namespace"), meta("name").unwrap_or_default())
}

/// The events of `obj`, of `kind`, into `related`.
async fn events_into(
    client: &Client,
    kind: Option<&str>,
    obj: &Value,
    related: &mut Related,
) -> Result<()> {
    let (ns, name) = ns_name(obj);
    let kind = kind.filter(|k| !k.is_empty());
    related.events = list_events(client, ns, kind, Some(name)).await?;
    Ok(())
}

/// Why a read failed, in a word where there is one.
fn why_not(e: &Error) -> String {
    match e {
        Error::Connect(kube::Error::Api(s)) if s.code == 403 => "forbidden".to_owned(),
        other => other.to_string(),
    }
}

/// The `gvr` objects of `ns` that `obj`'s `spec.selector` matches (a label
/// selector or a service's map); `None` without a selector.
async fn try_selected(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    obj: &Value,
) -> Option<Result<Vec<Value>>> {
    let selector = k9rs_filter::selector_string(obj.pointer("/spec/selector")?)?;
    if selector.is_empty() {
        return None;
    }
    let query = [("labelSelector", selector.as_str())];
    Some(try_items(client, gvr, ns, &query).await)
}

/// [`try_selected`], `None` too when they cannot be listed.
async fn selected(client: &Client, gvr: &Gvr, ns: Option<&str>, obj: &Value) -> Option<Vec<Value>> {
    try_selected(client, gvr, ns, obj).await?.ok()
}

/// The services an ingress sends to, and their endpoint slices.
async fn ingress_backends(client: &Client, ns: Option<&str>, obj: &Value, related: &mut Related) {
    let paths = obj
        .pointer("/spec/rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.pointer("/http/paths")?.as_array())
        .flatten()
        .filter_map(|p| p.get("backend"));
    let names: std::collections::BTreeSet<&str> = obj
        .pointer("/spec/defaultBackend")
        .into_iter()
        .chain(paths)
        .filter_map(|b| b.pointer("/service/name")?.as_str())
        .collect();
    if names.is_empty() {
        return;
    }
    let services = Gvr::core("v1", "services");
    let mut found = Vec::new();
    for name in &names {
        match get_object(client, &services, ns, name).await {
            Ok(service) => found.push(service),
            // Not there is an answer; anything else means "unknown".
            Err(Error::Connect(kube::Error::Api(e))) if e.code == 404 => {}
            Err(_) => return,
        }
    }
    related.services = Some(found);
    let names: Vec<&str> = names.into_iter().collect();
    let of_them = format!("kubernetes.io/service-name in ({})", names.join(","));
    let slices = Gvr::new("discovery.k8s.io", "v1", "endpointslices");
    let query = [("labelSelector", of_them.as_str())];
    related.endpoint_slices = items(client, &slices, ns, &query).await;
}

/// The items of one list request; `None` if it failed.
async fn items(
    client: &Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    query: &[(&str, &str)],
) -> Option<Vec<Value>> {
    try_items(client, gvr, namespace, query).await.ok()
}

/// The items of one list request.
async fn try_items(
    client: &Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    query: &[(&str, &str)],
) -> Result<Vec<Value>> {
    let path = collection_path(gvr, namespace);
    let mut list = get_json(client, &path, query, None).await?;
    match list.get_mut("items").map(Value::take) {
        Some(Value::Array(items)) => Ok(items),
        _ => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn describe_asks_for_what_the_kind_shows() {
        use k9rs_testkit::fake_api::{self, FakeServer, Reply};
        use serde_json::json;
        let (client, handle) = fake_api::mock_client();
        let server = FakeServer::spawn(handle, |_| {
            Reply::ok(json!({"items": [{"metadata": {"name": "x"}}]}))
        });
        let svc = json!({"metadata": {"name": "web", "namespace": "ns"}});
        let services = Gvr::core("v1", "services");
        let r = describe_related(&client, &services, Some("Service"), &svc).await;
        assert_eq!((r.events.len(), r.events_error), (1, None));
        assert_eq!(r.endpoint_slices.map(|s| s.len()), Some(1));
        assert_eq!(r.pods, None);
        let node = json!({"metadata": {"name": "n1"}});
        let r = describe_related(&client, &Gvr::nodes(), Some("Node"), &node).await;
        assert_eq!(r.pods.map(|p| p.len()), Some(1));

        let reqs = server.requests();
        assert_eq!(
            reqs[1].path,
            "/apis/discovery.k8s.io/v1/namespaces/ns/endpointslices"
        );
        assert_eq!(
            reqs[1].query_param("labelSelector"),
            Some("kubernetes.io%2Fservice-name%3Dweb")
        );
        assert_eq!(reqs[3].path, "/api/v1/pods");
        assert_eq!(
            reqs[3].query_param("fieldSelector"),
            Some("spec.nodeName%3Dn1")
        );
    }

    #[tokio::test]
    async fn why_reads_selected_pods_and_says_what_it_may_not_read() {
        use k9rs_testkit::fake_api::{self, FakeServer, Reply};
        use serde_json::json;
        let (client, handle) = fake_api::mock_client();
        let server = FakeServer::spawn(handle, |r| {
            if r.path.ends_with("/events") || r.path.ends_with("/jobs") {
                Reply::forbidden()
            } else {
                Reply::ok(json!({"items": [{"metadata": {"name": "x"}}]}))
            }
        });
        let svc = json!({"metadata": {"name": "web", "namespace": "ns"},
                         "spec": {"selector": {"app": "web"}}});
        let services = Gvr::core("v1", "services");
        let r = why_related(&client, &services, Some("Service"), &svc).await;
        assert_eq!(r.events_error.as_deref(), Some("forbidden"));
        assert_eq!(r.pods.map(|p| p.len()), Some(1));
        assert_eq!(r.endpoint_slices.map(|s| s.len()), Some(1));
        let cron = json!({"metadata": {"name": "nightly", "namespace": "ns"}});
        let r = why_related(&client, &Gvr::new("batch", "v1", "cronjobs"), None, &cron).await;
        assert_eq!((r.jobs, r.jobs_error.as_deref()), (None, Some("forbidden")));

        let reqs = server.requests();
        assert_eq!(reqs[1].path, "/api/v1/namespaces/ns/pods");
        assert_eq!(reqs[1].query_param("labelSelector"), Some("app%3Dweb"));
        assert_eq!(reqs[4].path, "/apis/batch/v1/namespaces/ns/jobs");
        assert_eq!(reqs[4].query_param("limit"), Some("500"));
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
        let t = fetch_table(&client, &Gvr::nodes(), None, Some("a=b,c"), None)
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
