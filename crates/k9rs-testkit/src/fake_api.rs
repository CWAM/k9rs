//! Fake Kubernetes API server for tests that need a `kube::Client` but no cluster.
//!
//! Approach: `kube::Client::new(service, default_namespace)` accepts any
//! `tower::Service<Request<Body>, Response = Response<Body>>`. [`mock_client`]
//! wires one to a `tower_test::mock` handle; tests script request/response pairs
//! on the handle.
//!
//! For anything beyond a single exchange use [`FakeServer`]: it answers every
//! request through a handler closure ([`Reply`]), records requests, and can
//! script watch responses (newline-delimited JSON events) and requests that
//! never complete ([`Reply::Hang`]).
//!
//! Exec and WebSocket tests need a real listener: use `k9rs-fakeapi`.

use std::sync::{Arc, Mutex, PoisonError};

use http::{Method, Request, Response, StatusCode};
use kube::Client;
use kube::client::Body;
use tower_test::mock;

/// The test-side handle: receives requests and sends responses.
pub type Handle = mock::Handle<Request<Body>, Response<Body>>;

/// A `kube::Client` whose HTTP layer is a mock, plus the handle to drive it.
pub fn mock_client() -> (Client, Handle) {
    let (service, handle) = mock::pair::<Request<Body>, Response<Body>>();
    (Client::new(service, "default"), handle)
}

/// A request as seen by the fake server.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    /// HTTP method.
    pub method: Method,
    /// URI path, e.g. `/api/v1/pods`.
    pub path: String,
    /// Raw query string without the leading `?`.
    pub query: String,
    /// The `Accept` header, if any.
    pub accept: Option<String>,
    /// The `Content-Type` header, if any (e.g. `application/merge-patch+json`).
    pub content_type: Option<String>,
    /// Request body bytes.
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// Value of query parameter `key`, if present (no percent-decoding).
    pub fn query_param(&self, key: &str) -> Option<&str> {
        self.query
            .split('&')
            .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    }

    /// Query parameters as `(key, value)` pairs (no percent-decoding).
    pub fn query_pairs(&self) -> Vec<(&str, &str)> {
        self.query
            .split('&')
            .filter(|kv| !kv.is_empty())
            .map(|kv| kv.split_once('=').unwrap_or((kv, "")))
            .collect()
    }

    /// `true` for a watch request (`watch=true`).
    pub fn is_watch(&self) -> bool {
        self.query_param("watch") == Some("true")
    }

    /// The body parsed as JSON.
    pub fn json_body(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// What the fake server answers to one request.
#[derive(Debug, Clone)]
pub enum Reply {
    /// A JSON body with a status code.
    Json(u16, serde_json::Value),
    /// A watch response: one JSON event per line (`{"type":"ADDED","object":{..}}`),
    /// then the stream ends, as when the server closes the connection.
    Watch(Vec<serde_json::Value>),
    /// A plain-text body (e.g. pod logs, one line per `\n`) with a status code;
    /// the stream ends after the body, as when the server closes the connection.
    Text(u16, String),
    /// Like [`Reply::Text`] with `200`, for bodies that are not UTF-8.
    Bytes(Vec<u8>),
    /// The given reply, after a pause (a slow server). Other requests are
    /// answered meanwhile.
    Delayed(std::time::Duration, Box<Reply>),
    /// Never answer (a quiet, open watch connection). The request stays pending
    /// until the server is dropped.
    Hang,
}

impl Reply {
    /// `200 OK` with a JSON body.
    pub fn ok(body: serde_json::Value) -> Self {
        Self::Json(200, body)
    }

    /// A `Status` failure body, as the API server sends it.
    pub fn status(code: u16, reason: &str, message: &str) -> Self {
        Self::Json(
            code,
            serde_json::json!({"kind":"Status","apiVersion":"v1","metadata":{},
                "status":"Failure","message":message,"reason":reason,"code":code}),
        )
    }

    /// `200 OK` with a plain-text body (see [`Reply::Text`]).
    pub fn text(body: impl Into<String>) -> Self {
        Self::Text(200, body.into())
    }

    /// `404 Not Found`.
    pub fn not_found() -> Self {
        Self::status(404, "NotFound", "not found")
    }

    /// `403 Forbidden`.
    pub fn forbidden() -> Self {
        Self::status(403, "Forbidden", "forbidden")
    }

    /// A list response (`{"kind":"List",...,"items":[..]}`) at `resource_version`.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "test helper: callers hand over values they build in place"
    )]
    pub fn list(items: Vec<serde_json::Value>, resource_version: &str) -> Self {
        Self::ok(serde_json::json!({"kind":"List","apiVersion":"v1",
            "metadata":{"resourceVersion":resource_version},"items":items}))
    }
}

/// Build a watch event line: `watch_event("ADDED", obj)`.
#[expect(
    clippy::needless_pass_by_value,
    reason = "test helper: callers hand over values they build in place"
)]
pub fn watch_event(kind: &str, object: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"type": kind, "object": object})
}

/// Build a `BOOKMARK` watch event carrying `resource_version`.
pub fn bookmark(resource_version: &str) -> serde_json::Value {
    watch_event(
        "BOOKMARK",
        serde_json::json!({"kind":"Pod","apiVersion":"v1",
            "metadata":{"resourceVersion":resource_version}}),
    )
}

/// A fake API server task answering requests from a [`Handle`] with a handler
/// closure. Dropping it stops the task (and any hanging requests).
pub struct FakeServer {
    log: Arc<Mutex<Vec<RecordedRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeServer {
    /// Spawn the server on the current tokio runtime. `handler` is called once per
    /// request, in arrival order.
    pub fn spawn<F>(mut handle: Handle, mut handler: F) -> Self
    where
        F: FnMut(&RecordedRequest) -> Reply + Send + 'static,
    {
        let log = Arc::new(Mutex::new(Vec::new()));
        let log2 = Arc::clone(&log);
        let task = tokio::spawn(async move {
            // Responders of `Reply::Hang` requests are parked here.
            let mut parked = Vec::new();
            while let Some((req, send)) = handle.next_request().await {
                let (parts, body) = req.into_parts();
                let body = body
                    .collect_bytes()
                    .await
                    .map(|b| b.to_vec())
                    .unwrap_or_default();
                let rec = RecordedRequest {
                    method: parts.method,
                    path: parts.uri.path().to_owned(),
                    query: parts.uri.query().unwrap_or_default().to_owned(),
                    accept: parts
                        .headers
                        .get(http::header::ACCEPT)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned),
                    content_type: parts
                        .headers
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned),
                    body,
                };
                let reply = handler(&rec);
                log2.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(rec);
                let (delay, reply) = match reply {
                    Reply::Delayed(by, then) => (Some(by), *then),
                    reply => (None, reply),
                };
                let (code, bytes) = match reply {
                    Reply::Json(code, v) => (code, v.to_string().into_bytes()),
                    Reply::Watch(events) => {
                        let mut out = String::new();
                        for e in events {
                            out.push_str(&e.to_string());
                            out.push('\n');
                        }
                        (200, out.into_bytes())
                    }
                    Reply::Text(code, text) => (code, text.into_bytes()),
                    Reply::Bytes(bytes) => (200, bytes),
                    Reply::Hang | Reply::Delayed(..) => {
                        parked.push(send);
                        continue;
                    }
                };
                let mut resp = Response::new(Body::from(bytes));
                *resp.status_mut() = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
                match delay {
                    Some(by) => {
                        tokio::spawn(async move {
                            tokio::time::sleep(by).await;
                            send.send_response(resp);
                        });
                    }
                    None => send.send_response(resp),
                }
            }
        });
        Self { log, task }
    }

    /// Every request received so far.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Number of requests whose path equals `path` (any method).
    pub fn count_path(&self, path: &str) -> usize {
        self.requests().iter().filter(|r| r.path == path).count()
    }

    /// Requests with the given method and path, in arrival order.
    pub fn matching(&self, method: &Method, path: &str) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == *method && r.path == path)
            .collect()
    }

    /// Number of non-watch GET requests to `path` (i.e. list calls).
    pub fn count_lists(&self, path: &str) -> usize {
        self.requests()
            .iter()
            .filter(|r| r.path == path && !r.is_watch() && r.method == Method::GET)
            .count()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn fake_server_routes_and_records() {
        let (client, handle) = mock_client();
        let server = FakeServer::spawn(handle, |req| match req.path.as_str() {
            "/version" => Reply::ok(json!({"gitVersion":"v1.30.0"})),
            _ => Reply::not_found(),
        });
        let ok = Request::get("/version").body(Vec::new()).unwrap();
        assert!(client.request_text(ok).await.unwrap().contains("v1.30"));
        let missing = Request::get("/nope?watch=true&x=1")
            .body(Vec::new())
            .unwrap();
        assert!(client.request_text(missing).await.is_err());
        let reqs = server.requests();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[1].is_watch());
        assert_eq!(reqs[1].query_param("x"), Some("1"));
        assert_eq!(server.count_path("/version"), 1);
    }
}
