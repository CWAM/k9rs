//! Node cordon, uncordon and drain.

use std::time::Duration;

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{Api, DeleteParams, EvictParams, ListParams, Patch, PatchParams};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;

use super::{OpError, OpOutcome, OpResult, api_for};

const MIRROR_POD: &str = "kubernetes.io/config.mirror";

/// Mark a node unschedulable.
pub async fn cordon(client: &Client, node: &str) -> OpResult {
    set_unschedulable(client, node, true).await
}

/// Mark a node schedulable again.
pub async fn uncordon(client: &Client, node: &str) -> OpResult {
    set_unschedulable(client, node, false).await
}

async fn set_unschedulable(client: &Client, node: &str, value: bool) -> OpResult {
    api_for(client, &Gvr::nodes(), None)
        .patch(
            node,
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {"unschedulable": value}})),
        )
        .await
        .map_err(|e| OpError::from_kube(e, &format!("node {node}")))?;
    let verb = if value { "Cordoned" } else { "Uncordoned" };
    Ok(OpOutcome::new(format!("{verb} node {node}")))
}

/// Options for [`drain`], mirroring `kubectl drain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainOpts {
    /// Skip DaemonSet-managed pods instead of refusing to drain.
    pub ignore_daemonsets: bool,
    /// Allow evicting pods that use `emptyDir` volumes (their data is lost).
    pub delete_emptydir_data: bool,
    /// Allow evicting pods without a controller (they will not be recreated).
    pub force: bool,
    /// Per-pod grace period override; `None` = the pod's own.
    pub grace_period: Option<u32>,
    /// Give up after this long; `None` waits forever.
    pub timeout: Option<Duration>,
    /// Pause before retrying a blocked (HTTP 429, PDB) eviction and between
    /// polls while waiting for a pod to disappear.
    pub retry_interval: Duration,
}

impl Default for DrainOpts {
    fn default() -> Self {
        Self {
            ignore_daemonsets: false,
            delete_emptydir_data: false,
            force: false,
            grace_period: None,
            timeout: Some(Duration::from_mins(5)),
            retry_interval: Duration::from_secs(5),
        }
    }
}

/// Progress of a [`drain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrainEvent {
    /// The node was cordoned.
    Cordoned,
    /// Pods to evict were determined.
    Planned {
        /// Pods that will be evicted.
        evict: usize,
        /// Pods skipped (mirror/DaemonSet/already terminating).
        skipped: usize,
    },
    /// A pod was skipped.
    Skipped {
        /// `namespace/name`.
        pod: String,
        /// Why.
        reason: String,
    },
    /// An eviction request is being made.
    Evicting(String),
    /// The eviction was refused (PodDisruptionBudget); will retry.
    Retrying(String),
    /// The eviction was accepted; waiting for the pod to go away.
    Evicted(String),
    /// The pod is gone.
    Gone(String),
    /// Eviction of this pod failed for good.
    Failed {
        /// `namespace/name`.
        pod: String,
        /// Why.
        error: String,
    },
    /// Finished successfully.
    Done,
}

/// What to do with one pod on the node.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Disposition {
    Evict,
    Skip(String),
    Block(String),
}

fn classify(pod: &Value, opts: &DrainOpts) -> Disposition {
    let annotations = pod.pointer("/metadata/annotations");
    if annotations.and_then(|a| a.get(MIRROR_POD)).is_some() {
        return Disposition::Skip("mirror pod (managed by the kubelet)".into());
    }
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        return Disposition::Skip("already terminating".into());
    }
    let phase = pod.pointer("/status/phase").and_then(Value::as_str);
    if matches!(phase, Some("Succeeded" | "Failed")) {
        return Disposition::Evict;
    }
    let controller = pod
        .pointer("/metadata/ownerReferences")
        .and_then(Value::as_array)
        .and_then(|refs| {
            refs.iter()
                .find(|r| r.get("controller").and_then(Value::as_bool) == Some(true))
        });
    match controller.and_then(|c| c.get("kind").and_then(Value::as_str)) {
        Some("DaemonSet") => {
            return if opts.ignore_daemonsets {
                Disposition::Skip("DaemonSet-managed".into())
            } else {
                Disposition::Block("DaemonSet-managed (use ignore_daemonsets)".into())
            };
        }
        None if !opts.force => {
            return Disposition::Block("not managed by a controller (use force)".into());
        }
        _ => {}
    }
    let has_emptydir = pod
        .pointer("/spec/volumes")
        .and_then(Value::as_array)
        .is_some_and(|vs| vs.iter().any(|v| v.get("emptyDir").is_some()));
    if has_emptydir && !opts.delete_emptydir_data {
        return Disposition::Block("uses emptyDir volumes (use delete_emptydir_data)".into());
    }
    Disposition::Evict
}

fn pod_key(pod: &Value) -> (String, String) {
    let s = |p: &str| {
        pod.pointer(p)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    (s("/metadata/namespace"), s("/metadata/name"))
}

fn emit(tx: Option<&UnboundedSender<DrainEvent>>, ev: DrainEvent) {
    if let Some(tx) = tx {
        // A closed receiver just means nobody is watching progress.
        let _ = tx.send(ev);
    }
}

/// Drain a node with the **Eviction API**, like `kubectl drain`.
///
/// 1. Lists the node's pods and classifies each; if any pod is not allowed by
///    `opts`, fails with [`OpError::DrainBlocked`] *before* changing anything
///    (kubectl cordons first; we validate first so a refused drain leaves the
///    node untouched).
/// 2. Cordons the node.
/// 3. Evicts all pods concurrently. HTTP 429 (a `PodDisruptionBudget` forbids
///    it right now) is retried every `retry_interval` until `timeout`.
/// 4. Waits until each evicted pod is gone (or replaced under the same name).
///
/// Mirror pods and, with `ignore_daemonsets`, DaemonSet pods are skipped.
/// Progress is reported on `events` (send errors are ignored).
pub async fn drain(
    client: &Client,
    node: &str,
    opts: &DrainOpts,
    events: Option<&UnboundedSender<DrainEvent>>,
) -> OpResult {
    let what = format!("node {node}");
    let pods = api_for(client, &Gvr::pods(), None)
        .list(&ListParams::default().fields(&format!("spec.nodeName={node}")))
        .await
        .map_err(|e| OpError::from_kube(e, &format!("pods on {what}")))?;

    let mut to_evict = Vec::new();
    let mut skipped = Vec::new();
    let mut blocked = Vec::new();
    for pod in &pods.items {
        let pod = serde_json::to_value(pod).map_err(|e| OpError::Api(e.to_string()))?;
        let (ns, name) = pod_key(&pod);
        match classify(&pod, opts) {
            Disposition::Evict => to_evict.push((ns, name, pod)),
            Disposition::Skip(r) => skipped.push((format!("{ns}/{name}"), r)),
            Disposition::Block(r) => blocked.push(format!("{ns}/{name}: {r}")),
        }
    }
    if !blocked.is_empty() {
        return Err(OpError::DrainBlocked(blocked));
    }

    cordon(client, node).await?;
    emit(events, DrainEvent::Cordoned);
    emit(
        events,
        DrainEvent::Planned {
            evict: to_evict.len(),
            skipped: skipped.len(),
        },
    );
    for (pod, reason) in &skipped {
        emit(
            events,
            DrainEvent::Skipped {
                pod: pod.clone(),
                reason: reason.clone(),
            },
        );
    }

    let deadline = opts.timeout.map(|t| Instant::now() + t);
    let results = futures::future::join_all(to_evict.iter().map(|(ns, name, pod)| async move {
        let key = format!("{ns}/{name}");
        let uid = pod
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let res = evict_one(client, ns, name, uid.as_deref(), opts, deadline, events).await;
        if let Err(e) = &res {
            emit(
                events,
                DrainEvent::Failed {
                    pod: key.clone(),
                    error: e.to_string(),
                },
            );
        }
        res.map_err(|e| format!("{key}: {e}"))
    }))
    .await;
    let failed: Vec<String> = results.into_iter().filter_map(Result::err).collect();
    if !failed.is_empty() {
        return Err(OpError::DrainIncomplete(failed));
    }
    emit(events, DrainEvent::Done);
    Ok(OpOutcome::new(format!(
        "Drained node {node}: {} pod(s) evicted, {} skipped",
        to_evict.len(),
        skipped.len()
    )))
}

fn timed_out(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

async fn evict_one(
    client: &Client,
    ns: &str,
    name: &str,
    uid: Option<&str>,
    opts: &DrainOpts,
    deadline: Option<Instant>,
    events: Option<&UnboundedSender<DrainEvent>>,
) -> Result<(), OpError> {
    let key = format!("{ns}/{name}");
    let pods: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(client.clone(), ns);
    let ep = EvictParams {
        delete_options: opts.grace_period.map(|g| DeleteParams {
            grace_period_seconds: Some(g),
            ..DeleteParams::default()
        }),
        ..EvictParams::default()
    };
    let timeout_err = || OpError::Timeout {
        what: format!("evicting {key}"),
        after: opts.timeout.unwrap_or_default(),
    };

    emit(events, DrainEvent::Evicting(key.clone()));
    loop {
        match pods.evict(name, &ep).await {
            Ok(_) => break,
            // Already gone.
            Err(kube::Error::Api(s)) if s.code == 404 => {
                emit(events, DrainEvent::Gone(key));
                return Ok(());
            }
            Err(e) if OpError::is_too_many_requests(&e) => {
                if timed_out(deadline) {
                    return Err(timeout_err());
                }
                emit(events, DrainEvent::Retrying(key.clone()));
                tokio::time::sleep(opts.retry_interval).await;
            }
            Err(e) => return Err(OpError::from_kube(e, &key)),
        }
    }
    emit(events, DrainEvent::Evicted(key.clone()));

    // Wait for the pod to disappear.
    let api = api_for(client, &Gvr::pods(), Some(ns));
    loop {
        match api.get(name).await {
            Err(kube::Error::Api(s)) if s.code == 404 => break,
            Ok(current) if uid.is_some() && current.metadata.uid.as_deref() != uid => break,
            Ok(_) => {}
            Err(e) => return Err(OpError::from_kube(e, &key)),
        }
        if timed_out(deadline) {
            return Err(OpError::Timeout {
                what: format!("waiting for {key} to terminate"),
                after: opts.timeout.unwrap_or_default(),
            });
        }
        tokio::time::sleep(opts.retry_interval).await;
    }
    emit(events, DrainEvent::Gone(key));
    Ok(())
}

#[cfg(test)]
mod classify_tests {
    use super::*;

    fn pod(extra: &Value) -> Value {
        let mut p = json!({"metadata": {"name": "p", "namespace": "n",
            "ownerReferences": [{"kind": "ReplicaSet", "controller": true, "name": "rs"}]},
            "spec": {}, "status": {"phase": "Running"}});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    }

    #[test]
    fn managed_pod_is_evicted() {
        assert_eq!(
            classify(&pod(&json!({})), &DrainOpts::default()),
            Disposition::Evict
        );
    }

    #[test]
    fn daemonset_needs_flag() {
        let p = pod(&json!({"metadata": {"name": "p", "namespace": "n",
            "ownerReferences": [{"kind": "DaemonSet", "controller": true}]}}));
        assert!(matches!(
            classify(&p, &DrainOpts::default()),
            Disposition::Block(_)
        ));
        let o = DrainOpts {
            ignore_daemonsets: true,
            ..DrainOpts::default()
        };
        assert!(matches!(classify(&p, &o), Disposition::Skip(_)));
    }

    #[test]
    fn unmanaged_and_emptydir_need_flags() {
        let bare = pod(&json!({"metadata": {"name": "p", "namespace": "n"}}));
        assert!(matches!(
            classify(&bare, &DrainOpts::default()),
            Disposition::Block(_)
        ));
        let o = DrainOpts {
            force: true,
            ..DrainOpts::default()
        };
        assert_eq!(classify(&bare, &o), Disposition::Evict);
        let ed = pod(&json!({"spec": {"volumes": [{"name": "v", "emptyDir": {}}]}}));
        assert!(matches!(
            classify(&ed, &DrainOpts::default()),
            Disposition::Block(_)
        ));
        let o = DrainOpts {
            delete_emptydir_data: true,
            ..DrainOpts::default()
        };
        assert_eq!(classify(&ed, &o), Disposition::Evict);
    }

    #[test]
    fn mirror_and_terminating_are_skipped() {
        let m = pod(&json!({"metadata": {"name": "p", "namespace": "n",
            "annotations": {MIRROR_POD: "x"}}}));
        assert!(matches!(
            classify(&m, &DrainOpts::default()),
            Disposition::Skip(_)
        ));
        let t = pod(&json!({"metadata": {"name": "p", "namespace": "n",
            "deletionTimestamp": "2026-01-01T00:00:00Z"}}));
        assert!(matches!(
            classify(&t, &DrainOpts::default()),
            Disposition::Skip(_)
        ));
    }

    #[test]
    fn finished_pods_are_always_evictable() {
        let done = pod(&json!({"metadata": {"name": "p", "namespace": "n"},
            "status": {"phase": "Succeeded"}}));
        assert_eq!(classify(&done, &DrainOpts::default()), Disposition::Evict);
    }
}
