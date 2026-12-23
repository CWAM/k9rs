//! Dedicated watches narrowed by the server: one object, or one object's events.

use futures::StreamExt;
use k9rs_core::{ConnState, Gvr, WatchEvent};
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
/// `403` ends the watch with a `Forbidden` status.
pub fn watch_events(client: Client, namespace: Option<&str>, field_selector: &str) -> Subscription {
    watch_fields(
        client,
        &Gvr::new("", "v1", "events"),
        namespace,
        field_selector,
    )
}

/// Watch one object (`metadata.name=`), without listing its siblings. A `403`
/// ends the watch with a `Forbidden` status.
pub fn watch_object(
    client: Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    name: &str,
) -> Subscription {
    watch_fields(client, gvr, namespace, &format!("metadata.name={name}"))
}

fn watch_fields(
    client: Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    field_selector: &str,
) -> Subscription {
    let (tx, rx) = mpsc::channel(1024);
    let ar = api_resource(gvr);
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
                    WatchEvent::Status(ConnState::Forbidden(e.to_string())),
                    true,
                ),
                Err(e) => {
                    failures += 1;
                    tracing::warn!(error = %e, "watch error");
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
