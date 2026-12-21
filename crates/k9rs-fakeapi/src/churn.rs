//! `--churn`: make the cluster visibly change.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::http::promote;
use crate::store::Store;

/// Create, start, bump and delete pods in namespace `default` forever.
pub async fn run(store: Arc<Store>, every: Duration) {
    let Some(pods) = store.find("", "v1", "pods") else {
        return;
    };
    let ns = "default";
    let mut tick = tokio::time::interval(every);
    let mut n: u64 = 0;
    let mut live: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut pending: Option<String> = None;
    loop {
        tick.tick().await;
        n += 1;
        match n % 4 {
            1 => {
                let name = format!("churn-{n}");
                let pod = json!({
                    "metadata": {"name": name, "namespace": ns, "labels": {"app": "churn"}},
                    "spec": {"nodeName": "k9rs-worker", "containers": [{"name": "main", "image": "registry.k8s.io/pause:3.10"}]},
                });
                if store.create(&pods, Some(ns), pod).is_ok() {
                    live.push_back(name.clone());
                    pending = Some(name);
                }
            }
            2 => {
                if let Some(name) = pending.take() {
                    promote(&store, ns, &name);
                }
            }
            3 => {
                // A crashing pod's restart counter keeps climbing.
                let _ = store.update(&pods, Some(ns), "crashloop", |p| {
                    if let Some(c) = p.pointer_mut("/status/containerStatuses/0") {
                        let r = c["restartCount"].as_i64().unwrap_or(0);
                        c["restartCount"] = Value::from(r + 1);
                    }
                    Ok(())
                });
            }
            _ => {
                if live.len() > 3
                    && let Some(old) = live.pop_front()
                {
                    let _ = store.delete(&pods, Some(ns), &old);
                }
            }
        }
    }
}
