//! A live watch of the events of one object.

use futures::StreamExt;
use k9rs_core::{ConnState, WatchEvent};
use kube::Client;
use kube::api::{Api, DynamicObject};
use kube::runtime::{WatchStreamExt, watcher};
use tokio::sync::mpsc;

use crate::session::Subscription;
use crate::util::{api_resource, convert_event};

/// Watch the core `events` matching `field_selector`
/// (`involvedObject.uid=…`), in `namespace` or in all namespaces.
///
/// The server does the filtering, so only that object's events are sent. A
/// `403` ends the watch with a `Failed` status.
pub fn watch_events(client: Client, namespace: Option<&str>, field_selector: &str) -> Subscription {
    let (tx, rx) = mpsc::channel(1024);
    let ar = api_resource(&k9rs_core::Gvr::new("", "v1", "events"));
    let api: Api<DynamicObject> = match namespace {
        Some(ns) => Api::namespaced_with(client, ns, &ar),
        None => Api::all_with(client, &ar),
    };
    let config = watcher::Config::default().fields(field_selector);
    let task = tokio::spawn(async move {
        let _ = tx.send(WatchEvent::Status(ConnState::Connecting)).await;
        let stream = watcher(api, config).default_backoff();
        futures::pin_mut!(stream);
        let mut failures = 0u32;
        while let Some(item) = stream.next().await {
            let (event, stop) = match item {
                Ok(ev) => {
                    failures = 0;
                    (convert_event(ev), false)
                }
                Err(e) if crate::reflector::is_forbidden(&e) => (
                    WatchEvent::Status(ConnState::Failed(format!("forbidden: {e}"))),
                    true,
                ),
                Err(e) => {
                    failures += 1;
                    tracing::warn!(error = %e, "event watch error");
                    let state = ConnState::Reconnecting { attempt: failures };
                    (WatchEvent::Status(state), false)
                }
            };
            if tx.send(event).await.is_err() || stop {
                break;
            }
        }
    });
    Subscription::new(rx, task)
}
