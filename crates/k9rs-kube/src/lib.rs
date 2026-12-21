//! Kubernetes data plane. **No UI dependencies.**
//!
//! Contract with the rest of the app:
//!
//! * [`ClusterSession::connect`] builds a session for the current kube context.
//! * [`ClusterSession::subscribe`] opens a watch for a `(Gvr, Scope)` and returns a
//!   [`Subscription`] that yields [`k9rs_core::WatchEvent`]s of raw objects
//!   (`serde_json::Value`). Dropping the subscription cancels the watch.
//!
//! Phase 0 starts one watch per subscription; the shared, ref-counted
//! `ReflectorManager` of ADR-0001 replaces the internals in Phase 1 without
//! changing this API.

use futures::StreamExt;
use k9rs_core::{ConnState, Gvr, Scope, WatchEvent};
use kube::api::{Api, ApiResource, DynamicObject};
use kube::runtime::{WatchStreamExt, watcher};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Errors from the data plane.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Could not build a client from the kubeconfig/in-cluster environment.
    #[error("cannot connect to cluster: {0}")]
    Connect(#[from] kube::Error),
    /// The kubeconfig could not be read.
    #[error("cannot read kubeconfig: {0}")]
    Kubeconfig(#[from] kube::config::KubeconfigError),
}

/// One connection to one cluster context. Dropping it drops its subscriptions' client.
#[derive(Clone)]
pub struct ClusterSession {
    client: kube::Client,
}

impl ClusterSession {
    /// Connect using the default kubeconfig resolution (`KUBECONFIG`, `~/.kube/config`,
    /// in-cluster).
    pub async fn connect() -> Result<Self, Error> {
        let config = kube::Config::infer()
            .await
            .map_err(kube::Error::InferConfig)?;
        Ok(Self {
            client: kube::Client::try_from(config)?,
        })
    }

    /// Wrap an existing client (tests use `k9rs-testkit`'s mock client).
    pub fn from_client(client: kube::Client) -> Self {
        Self { client }
    }

    /// Start watching `gvr` in `scope`.
    pub fn subscribe(&self, gvr: &Gvr, scope: &Scope) -> Subscription {
        let (tx, rx) = mpsc::channel(1024);
        let api = dynamic_api(self.client.clone(), gvr, scope);
        let task = tokio::spawn(async move {
            let _ = tx.send(WatchEvent::Status(ConnState::Connecting)).await;
            let stream = watcher(api, watcher::Config::default()).default_backoff();
            futures::pin_mut!(stream);
            let mut failures = 0u32;
            while let Some(item) = stream.next().await {
                let event = match item {
                    Ok(ev) => {
                        failures = 0;
                        convert(ev)
                    }
                    Err(e) => {
                        failures += 1;
                        tracing::warn!(error = %e, "watch error");
                        WatchEvent::Status(ConnState::Reconnecting { attempt: failures })
                    }
                };
                if tx.send(event).await.is_err() {
                    break; // subscriber gone
                }
            }
        });
        Subscription { rx, task }
    }
}

fn dynamic_api(client: kube::Client, gvr: &Gvr, scope: &Scope) -> Api<DynamicObject> {
    let ar = ApiResource {
        group: gvr.group.clone(),
        version: gvr.version.clone(),
        api_version: gvr.api_version(),
        kind: String::new(),
        plural: gvr.resource.clone(),
    };
    match scope {
        Scope::Namespace(ns) => Api::namespaced_with(client, ns, &ar),
        Scope::Cluster | Scope::AllNamespaces => Api::all_with(client, &ar),
    }
}

fn to_value(obj: &DynamicObject) -> serde_json::Value {
    serde_json::to_value(obj).unwrap_or(serde_json::Value::Null)
}

fn convert(ev: watcher::Event<DynamicObject>) -> WatchEvent {
    match ev {
        watcher::Event::Init => WatchEvent::Init,
        watcher::Event::InitApply(o) => WatchEvent::InitApply(to_value(&o)),
        watcher::Event::InitDone => WatchEvent::InitDone,
        watcher::Event::Apply(o) => WatchEvent::Apply(to_value(&o)),
        watcher::Event::Delete(o) => WatchEvent::Delete(to_value(&o)),
    }
}

/// A live watch. Dropping it cancels the underlying task.
pub struct Subscription {
    /// Events in order. Closed when the watch ends.
    pub rx: mpsc::Receiver<WatchEvent>,
    task: JoinHandle<()>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn converts_events() {
        let obj: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "a"}
        }))
        .unwrap();
        match convert(watcher::Event::Apply(obj)) {
            WatchEvent::Apply(v) => assert_eq!(v["metadata"]["name"], "a"),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(convert(watcher::Event::Init), WatchEvent::Init);
    }

    #[tokio::test]
    async fn api_error_reports_reconnecting() {
        use http::{Response, StatusCode};
        use kube::client::Body;

        let (client, mut handle) = k9rs_testkit::fake_api::mock_client();
        let session = ClusterSession::from_client(client);
        let mut sub = session.subscribe(&Gvr::core("v1", "pods"), &Scope::AllNamespaces);
        assert_eq!(
            sub.rx.recv().await,
            Some(WatchEvent::Status(ConnState::Connecting))
        );

        let status = json!({"kind":"Status","apiVersion":"v1","status":"Failure",
            "message":"boom","reason":"InternalError","code":500});
        let mut resp = Response::new(Body::from(status.to_string().into_bytes()));
        *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        // `Init` is emitted before the first request is sent.
        assert_eq!(sub.rx.recv().await, Some(WatchEvent::Init));
        let (req, send) = handle.next_request().await.expect("request");
        assert_eq!(req.uri().path(), "/api/v1/pods");
        send.send_response(resp);

        assert_eq!(
            sub.rx.recv().await,
            Some(WatchEvent::Status(ConnState::Reconnecting { attempt: 1 }))
        );
    }
}
