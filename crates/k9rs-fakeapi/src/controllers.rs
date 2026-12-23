//! `--controllers`: just enough of the `ReplicaSet` controller that a deleted pod
//! comes back.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::http::promote;
use crate::store::{EvKind, Store, WatchStart};

/// How long a deletion settles, and how long the replacement stays `Pending`.
const DELAY: Duration = Duration::from_millis(300);

/// Replace every deleted pod of a `ReplicaSet` that still wants it, until the
/// store goes away.
pub async fn run(store: Arc<Store>) {
    let WatchStart::Snapshot { mut rx, .. } = store.watch("", "pods", None) else {
        return;
    };
    let mut n: u32 = 0;
    loop {
        let event = match rx.recv().await {
            Ok(e) => e,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        if event.kind != EvKind::Deleted
            || !event.key.group.is_empty()
            || event.key.plural != "pods"
        {
            continue;
        }
        tokio::time::sleep(DELAY).await;
        n += 1;
        if let Some(name) = replace(&store, &event.key.ns, &event.obj, n) {
            let (store, ns) = (store.clone(), event.key.ns.clone());
            tokio::spawn(async move {
                tokio::time::sleep(DELAY).await;
                promote(&store, &ns, &name);
            });
        }
    }
}

/// Create a `Pending` copy of `pod` if its `ReplicaSet` is short of pods. Returns
/// the new pod's name.
fn replace(store: &Store, ns: &str, pod: &Value, n: u32) -> Option<String> {
    let owner = pod
        .pointer("/metadata/ownerReferences")?
        .as_array()?
        .iter()
        .find(|r| r["kind"] == "ReplicaSet")?;
    let uid = owner["uid"].as_str()?;
    let (_, sets) = store.list("apps", "replicasets", Some(ns));
    let set = sets.iter().find(|s| s["metadata"]["uid"] == uid)?;
    let wanted = set
        .pointer("/spec/replicas")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let siblings = store.owned_by(uid);
    let have = siblings.iter().filter(|k| k.plural == "pods").count();
    if have as u64 >= wanted {
        return None;
    }
    let name = format!("{}-r{n:04}", owner["name"].as_str()?);
    let new = json!({
        "metadata": {
            "name": name, "namespace": ns,
            "labels": pod["metadata"]["labels"],
            "ownerReferences": pod["metadata"]["ownerReferences"],
        },
        "spec": pod["spec"],
    });
    let pods = store.find("", "v1", "pods")?;
    store.create(&pods, Some(ns), new).ok()?;
    Some(name)
}
