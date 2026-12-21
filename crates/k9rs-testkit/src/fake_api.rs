//! Fake Kubernetes API server for tests that need a `kube::Client` but no cluster.
//!
//! Approach: `kube::Client::new(service, default_namespace)` accepts any
//! `tower::Service<Request<Body>, Response = Response<Body>>`. [`mock_client`]
//! wires one to a `tower_test::mock` handle; tests script request/response pairs
//! on the handle.
//!
//! Planned (Phase 1): a scripted *watch* helper that streams `WatchEvent` JSON
//! lines, and a `wiremock`-based variant for exec/WebSocket tests, which need a
//! real listener.

use http::{Request, Response};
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn answers_a_raw_request() {
        let (client, mut handle) = mock_client();
        let server = tokio::spawn(async move {
            let (req, send) = handle.next_request().await.expect("request");
            assert_eq!(req.uri().path(), "/api/v1/namespaces/default/pods");
            let body = json!({"kind":"PodList","apiVersion":"v1","metadata":{},"items":[]});
            send.send_response(Response::new(Body::from(body.to_string().into_bytes())));
        });
        let req = Request::get("/api/v1/namespaces/default/pods")
            .body(Vec::new())
            .unwrap();
        let text = client.request_text(req).await.unwrap();
        assert!(text.contains("PodList"));
        server.await.unwrap();
    }
}
