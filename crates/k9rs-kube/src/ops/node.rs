//! Node cordon, uncordon and drain.

use std::time::Duration;

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{Api, DeleteParams, EvictParams, ListParams, Patch, PatchParams, Preconditions};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{OpError, OpOutcome, OpResult, api_for};

const MIRROR_POD: &str = "kubernetes.io/config.mirror";
/// How long a cancelled drain waits for the answer to an eviction already sent,
/// so that it can say whether the pod was evicted.
const CANCEL_GRACE: Duration = Duration::from_secs(5);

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
///
/// Cancelling `cancel` stops retries and waiting and fails with
/// [`OpError::DrainCancelled`], which says which evictions the server had
/// accepted. Those cannot be undone, and the node stays cordoned.
/// Progress is reported on `events` (send errors are ignored).
pub async fn drain(
    client: &Client,
    node: &str,
    opts: &DrainOpts,
    cancel: &CancellationToken,
    events: Option<&UnboundedSender<DrainEvent>>,
) -> OpResult {
    let what = format!("node {node}");
    let nothing_done = |pending| OpError::DrainCancelled {
        cordoned: false,
        evicted: Vec::new(),
        pending,
    };
    let pods_api = api_for(client, &Gvr::pods(), None);
    let selector = ListParams::default().fields(&format!("spec.nodeName={node}"));
    let pods = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(nothing_done(Vec::new())),
        r = pods_api.list(&selector) => r,
    };
    let pods = pods.map_err(|e| OpError::from_kube(e, &format!("pods on {what}")))?;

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
    if cancel.is_cancelled() {
        return Err(nothing_done(
            to_evict
                .iter()
                .map(|(ns, name, _)| format!("{ns}/{name}"))
                .collect(),
        ));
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
    let drain = Drain {
        client,
        opts,
        deadline,
        cancel,
        events,
    };
    let results = futures::future::join_all(to_evict.iter().map(|(ns, name, pod)| {
        let drain = &drain;
        async move {
            let key = format!("{ns}/{name}");
            let uid = pod.pointer("/metadata/uid").and_then(Value::as_str);
            let res = drain.evict_one(ns, name, uid).await;
            if let Err(Stop::Failed(e)) = &res {
                emit(
                    events,
                    DrainEvent::Failed {
                        pod: key.clone(),
                        error: e.to_string(),
                    },
                );
            }
            (key, res)
        }
    }))
    .await;
    unfinished(results)?;
    emit(events, DrainEvent::Done);
    Ok(OpOutcome::new(format!(
        "Drained node {node}: {} pod(s) evicted, {} skipped",
        to_evict.len(),
        skipped.len()
    )))
}

/// The error of a drain in which not every pod is gone.
fn unfinished(results: Vec<(String, Result<(), Stop>)>) -> Result<(), OpError> {
    let mut failed = Vec::new();
    let (mut evicted, mut pending) = (Vec::new(), Vec::new());
    let mut cancelled = false;
    for (key, res) in results {
        match res {
            Ok(()) => evicted.push(key),
            Err(Stop::Failed(e)) => failed.push((key, e)),
            Err(Stop::Cancelled { accepted }) => {
                cancelled = true;
                if accepted {
                    evicted.push(key);
                } else {
                    pending.push(key);
                }
            }
        }
    }
    if cancelled {
        pending.extend(failed.into_iter().map(|(key, _)| key));
        return Err(OpError::DrainCancelled {
            cordoned: true,
            evicted,
            pending,
        });
    }
    if failed.is_empty() {
        return Ok(());
    }
    Err(OpError::DrainIncomplete(
        failed
            .into_iter()
            .map(|(key, e)| format!("{key}: {e}"))
            .collect(),
    ))
}

fn timed_out(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

/// Why one pod did not finish.
enum Stop {
    Failed(OpError),
    /// Cancelled; `accepted` if the server had taken the eviction.
    Cancelled {
        accepted: bool,
    },
}

/// What the per-pod evictions of one drain share.
struct Drain<'a> {
    client: &'a Client,
    opts: &'a DrainOpts,
    deadline: Option<Instant>,
    cancel: &'a CancellationToken,
    events: Option<&'a UnboundedSender<DrainEvent>>,
}

impl Drain<'_> {
    /// Sleep before the next attempt; `false` when cancelled meanwhile.
    async fn pause(&self) -> bool {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => false,
            () = tokio::time::sleep(self.opts.retry_interval) => true,
        }
    }

    async fn evict_one(&self, ns: &str, name: &str, uid: Option<&str>) -> Result<(), Stop> {
        let key = format!("{ns}/{name}");
        let pods: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(self.client.clone(), ns);
        let ep = EvictParams {
            // The UID keeps a retried eviction off a pod that has taken the
            // name since the drain listed it.
            delete_options: Some(DeleteParams {
                grace_period_seconds: self.opts.grace_period,
                preconditions: uid.map(|u| Preconditions {
                    uid: Some(u.to_owned()),
                    resource_version: None,
                }),
                ..DeleteParams::default()
            }),
            ..EvictParams::default()
        };
        let not_accepted = Stop::Cancelled { accepted: false };

        if self.cancel.is_cancelled() {
            return Err(not_accepted);
        }
        emit(self.events, DrainEvent::Evicting(key.clone()));
        loop {
            // An eviction already on the wire is not abandoned at once: its
            // answer decides what the report says about this pod.
            let request = pods.evict(name, &ep);
            tokio::pin!(request);
            let answer = tokio::select! {
                r = &mut request => r,
                () = self.cancel.cancelled() => {
                    match tokio::time::timeout(CANCEL_GRACE, &mut request).await {
                        Ok(r) => r,
                        Err(_) => return Err(not_accepted),
                    }
                }
            };
            match answer {
                Ok(_) => break,
                // Already gone.
                Err(kube::Error::Api(s)) if s.code == 404 => {
                    emit(self.events, DrainEvent::Gone(key));
                    return Ok(());
                }
                // Refused for the UID: the listed pod is gone if the name is
                // now free or another pod's.
                Err(kube::Error::Api(s)) if s.code == 409 && uid.is_some() => {
                    match pods.get_opt(name).await {
                        Ok(now) if now.as_ref().and_then(|p| p.metadata.uid.as_deref()) != uid => {
                            emit(self.events, DrainEvent::Gone(key));
                            return Ok(());
                        }
                        _ => return Err(Stop::Failed(OpError::from_status(&s, &key))),
                    }
                }
                Err(e) if OpError::is_too_many_requests(&e) => {
                    if timed_out(self.deadline) {
                        return Err(Stop::Failed(OpError::Timeout {
                            what: format!("evicting {key}"),
                            after: self.opts.timeout.unwrap_or_default(),
                        }));
                    }
                    emit(self.events, DrainEvent::Retrying(key.clone()));
                    if !self.pause().await {
                        return Err(not_accepted);
                    }
                }
                Err(e) => return Err(Stop::Failed(OpError::from_kube(e, &key))),
            }
        }
        emit(self.events, DrainEvent::Evicted(key.clone()));
        self.wait_gone(ns, name, uid, &key).await?;
        emit(self.events, DrainEvent::Gone(key));
        Ok(())
    }

    /// Wait for an evicted pod to disappear.
    async fn wait_gone(
        &self,
        ns: &str,
        name: &str,
        uid: Option<&str>,
        key: &str,
    ) -> Result<(), Stop> {
        let api = api_for(self.client, &Gvr::pods(), Some(ns));
        let cancelled = || Stop::Cancelled { accepted: true };
        loop {
            let got = tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(cancelled()),
                r = api.get(name) => r,
            };
            match got {
                Err(kube::Error::Api(s)) if s.code == 404 => return Ok(()),
                Ok(current) if uid.is_some() && current.metadata.uid.as_deref() != uid => {
                    return Ok(());
                }
                Ok(_) => {}
                Err(e) => return Err(Stop::Failed(OpError::from_kube(e, key))),
            }
            if timed_out(self.deadline) {
                return Err(Stop::Failed(OpError::Timeout {
                    what: format!("waiting for {key} to terminate"),
                    after: self.opts.timeout.unwrap_or_default(),
                }));
            }
            if !self.pause().await {
                return Err(cancelled());
            }
        }
    }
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
    fn drain_evicts_skips_or_blocks_each_kind_of_pod() {
        let daemon = json!({"metadata": {"name": "p", "namespace": "n",
            "ownerReferences": [{"kind": "DaemonSet", "controller": true}]}});
        let bare = json!({"metadata": {"name": "p", "namespace": "n"}});
        let empty_dir = json!({"spec": {"volumes": [{"name": "v", "emptyDir": {}}]}});
        let mirror = json!({"metadata": {"name": "p", "namespace": "n",
            "annotations": {MIRROR_POD: "x"}}});
        let terminating = json!({"metadata": {"name": "p", "namespace": "n",
            "deletionTimestamp": "2026-01-01T00:00:00Z"}});
        let done = json!({"metadata": {"name": "p", "namespace": "n"},
            "status": {"phase": "Succeeded"}});
        let none = DrainOpts::default;
        for (case, extra, opts, want) in [
            ("managed", json!({}), none(), "evict"),
            ("daemonset", daemon.clone(), none(), "block"),
            (
                "ignored daemonset",
                daemon,
                DrainOpts {
                    ignore_daemonsets: true,
                    ..none()
                },
                "skip",
            ),
            ("unmanaged", bare.clone(), none(), "block"),
            (
                "forced",
                bare,
                DrainOpts {
                    force: true,
                    ..none()
                },
                "evict",
            ),
            ("emptyDir", empty_dir.clone(), none(), "block"),
            (
                "deletable emptyDir",
                empty_dir,
                DrainOpts {
                    delete_emptydir_data: true,
                    ..none()
                },
                "evict",
            ),
            ("mirror", mirror, none(), "skip"),
            ("terminating", terminating, none(), "skip"),
            ("finished", done, none(), "evict"),
        ] {
            let got = match classify(&pod(&extra), &opts) {
                Disposition::Evict => "evict",
                Disposition::Skip(_) => "skip",
                Disposition::Block(_) => "block",
            };
            assert_eq!(got, want, "{case}");
        }
    }
}
