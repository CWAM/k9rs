//! A live table: one background task per open table view that turns
//! [`WatchEvent`]s into rendered [`Delta`]s, batched per flush interval.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use k9rs_core::{Action, Delta, Gvr, ObjectKey, Row, Scope, WatchEvent};
use k9rs_kube::{MetricsState, MetricsSubscription, SharedEvent, SharedSubscription};
use k9rs_resources::{Descriptor, MetricsSet, Registry, RenderCtx, node_usage, pod_usage};
use kube::Client;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::cluster::fetch_table;
use crate::drill::{RowFilter, row_matches};
use crate::multi::Watch;
use crate::pf;

/// `(namespace, name)` of a stored object.
pub type StoreKey = (Option<String>, String);
/// The objects a view currently shows (shared with the controller for YAML/drill).
pub type Store = HashMap<StoreKey, Arc<Value>>;

/// Flush interval: deltas are batched per this period.
pub const FLUSH: Duration = Duration::from_millis(50);
/// Minimum spacing of Table re-fetches in fallback mode.
const TABLE_REFETCH: Duration = Duration::from_millis(500);

/// Aborts the task on drop.
pub struct TaskGuard(pub JoinHandle<()>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Everything a live table needs.
pub struct LiveArgs {
    /// The unique GVR the TUI view listens on.
    pub view_gvr: Gvr,
    /// The real resource.
    pub data_gvr: Gvr,
    /// Watch scope.
    pub scope: Scope,
    /// Is the resource namespaced.
    pub namespaced: bool,
    /// Descriptor, or `None` for the server-side Table fallback.
    pub desc: Option<Arc<Descriptor>>,
    /// Client-side restriction.
    pub filter: RowFilter,
    /// Show the containers of this pod (`namespace`, `name`).
    pub containers_of: Option<(String, String)>,
    /// Watch subscription (several merged for a multi-namespace view).
    pub sub: Watch,
    /// Metrics subscriptions, one per listed namespace (empty when the
    /// descriptor uses none).
    pub metrics: Vec<MetricsSubscription>,
    /// Nodes view only: a full pods watch used to fill the `PODS` column.
    /// A full watch (not metadata-only) is needed because `spec.nodeName` is
    /// not part of object metadata. It lives and dies with the nodes view.
    pub pods: Option<SharedSubscription>,
    /// Active port-forwards (pods and services get a `PF` column).
    pub forwards: Option<watch::Receiver<Arc<pf::Marks>>>,
    /// Shared object store.
    pub store: Arc<Mutex<Store>>,
    /// Where actions go.
    pub tx: UnboundedSender<Action>,
    /// API client (Table fallback).
    pub client: Client,
}

fn store_key(obj: &Value) -> Option<StoreKey> {
    let name = obj.pointer("/metadata/name")?.as_str()?.to_owned();
    let ns = obj
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((ns, name))
}

fn present_row(mut row: Row, view_gvr: &Gvr) -> Row {
    row.key.gvr = view_gvr.clone();
    row
}

/// Build a [`MetricsSet`] from a poll result.
pub fn metrics_set(state: &MetricsState) -> Option<MetricsSet> {
    let mut set = MetricsSet::new();
    fill_metrics(&mut set, state).then_some(set)
}

/// Add a poll result to `set`; `false` when it holds no data.
pub fn fill_metrics(set: &mut MetricsSet, state: &MetricsState) -> bool {
    match state {
        MetricsState::Pods(pods) => {
            for p in pods.iter() {
                let containers = p.containers.iter().map(|c| {
                    (
                        c.name.as_str(),
                        c.usage.cpu.as_str(),
                        c.usage.memory.as_str(),
                    )
                });
                let namespace = p.metadata.namespace.clone();
                let (key, containers) = pod_usage(namespace, &p.metadata.name, containers);
                set.insert_pod_containers(key, containers);
            }
        }
        MetricsState::Nodes(nodes) => {
            for n in nodes.iter() {
                let (key, sample) = node_usage(&n.metadata.name, &n.usage.cpu, &n.usage.memory);
                set.insert_object(key, sample);
            }
        }
        MetricsState::Pending | MetricsState::Unavailable => return false,
    }
    true
}

/// Counts pods per node from a pods watch.
#[derive(Default)]
struct PodCounts {
    node_of: HashMap<StoreKey, String>,
    counts: HashMap<String, usize>,
}

impl PodCounts {
    fn set(&mut self, pod: &Value, present: bool) -> bool {
        let Some(key) = store_key(pod) else {
            return false;
        };
        let node = pod
            .pointer("/spec/nodeName")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        let old = self.node_of.get(&key).cloned();
        let new = if present { node } else { None };
        if old == new {
            return false;
        }
        if let Some(o) = &old {
            // Keep a zero entry so a drained node shows 0, not "unknown".
            if let Some(c) = self.counts.get_mut(o) {
                *c = c.saturating_sub(1);
            }
        }
        match new {
            Some(n) => {
                *self.counts.entry(n.clone()).or_insert(0) += 1;
                self.node_of.insert(key, n);
            }
            None => {
                self.node_of.remove(&key);
            }
        }
        true
    }

    fn apply(&mut self, ev: &WatchEvent) -> bool {
        match ev {
            WatchEvent::Init => {
                let had = !self.node_of.is_empty();
                self.node_of.clear();
                self.counts.values_mut().for_each(|c| *c = 0);
                had
            }
            WatchEvent::InitApply(o) | WatchEvent::Apply(o) => self.set(o, true),
            WatchEvent::Delete(o) => self.set(o, false),
            WatchEvent::InitDone => true,
            WatchEvent::Status(_) => false,
        }
    }

    fn fill(&self, set: &mut MetricsSet) {
        for (n, c) in &self.counts {
            set.set_node_pod_count(n.clone(), *c);
        }
    }
}

impl Watch {
    /// [`Watch::recv`] without copying the objects of a single watch (see
    /// [`SharedSubscription::recv_shared`]). Merged watches already own theirs.
    async fn recv_shared(&mut self) -> Option<SharedEvent> {
        if let Self::One(sub) = self {
            return sub.recv_shared().await;
        }
        Some(match self.recv().await? {
            WatchEvent::Init => SharedEvent::Init,
            WatchEvent::InitApply(o) => SharedEvent::InitApply(Arc::new(o)),
            WatchEvent::InitDone => SharedEvent::InitDone,
            WatchEvent::Apply(o) => SharedEvent::Apply(Arc::new(o)),
            WatchEvent::Delete(o) => SharedEvent::Delete(o),
            WatchEvent::Status(c) => SharedEvent::Status(c),
        })
    }
}

async fn pod_event(p: &mut Option<SharedSubscription>) -> Option<WatchEvent> {
    let Some(sub) = p else {
        return std::future::pending().await;
    };
    let ev = sub.rx.recv().await;
    if ev.is_none() {
        // A closed channel would otherwise be polled in a busy loop.
        *p = None;
    }
    ev
}

struct Renderer {
    desc: Arc<Descriptor>,
    view_gvr: Gvr,
    all_ns: bool,
    containers: bool,
    /// Where the `PF` column is, and what to mark in it.
    marks: Option<(pf::PfColumn, Arc<pf::Marks>)>,
    resource: String,
}

impl Renderer {
    fn present(&self, row: Row) -> Row {
        let mut row = present_row(row, &self.view_gvr);
        if let Some((column, marks)) = &self.marks {
            column.fill(&mut row, &self.resource, marks);
        }
        row
    }

    fn rows<'a>(
        &self,
        objs: impl Iterator<Item = &'a Arc<Value>>,
        metrics: Option<&MetricsSet>,
    ) -> Vec<Row> {
        let rc = RenderCtx {
            all_namespaces: self.all_ns,
            metrics,
        };
        let mut out = Vec::new();
        for o in objs {
            if self.containers {
                for c in Registry::container_objects(o) {
                    out.extend(self.desc.render(&c, &rc));
                }
            } else {
                out.extend(self.desc.render(o, &rc));
            }
        }
        out.into_iter().map(|r| self.present(r)).collect()
    }
}

/// Run until the subscription closes (or the task is aborted).
pub async fn run(mut a: LiveArgs) {
    let table_mode = a.desc.is_none();
    let mut table_desc: Option<Arc<Descriptor>> = None;
    if table_mode {
        match fetch_table(&a.client, &a.data_gvr, &a.scope).await {
            Ok(t) => {
                table_desc = Some(Arc::new(Descriptor::from_table_columns(
                    a.data_gvr.clone(),
                    a.namespaced,
                    &t.column_definitions,
                )));
            }
            Err(e) => {
                let _ =
                    a.tx.send(Action::Error(format!("{}: {e}", a.data_gvr.resource)));
                return;
            }
        }
    }
    let Some(desc) = a.desc.clone().or(table_desc) else {
        return;
    };
    // Several namespaces arrive as `AllNamespaces`: the column tells them apart.
    let all_ns = matches!(a.scope, Scope::AllNamespaces) && a.namespaced;
    let mut cols = desc.column_specs(all_ns);
    let marks = a
        .forwards
        .as_mut()
        .filter(|_| pf::has_column(&a.data_gvr) && a.containers_of.is_none())
        .map(|rx| {
            let column = pf::PfColumn::find_or_add(&mut cols);
            (column, rx.borrow_and_update().clone())
        });
    if marks.is_none() {
        a.forwards = None;
    }
    let _ = a.tx.send(Action::SetColumns(a.view_gvr.clone(), cols));
    let mut r = Renderer {
        desc: desc.clone(),
        view_gvr: a.view_gvr.clone(),
        all_ns,
        containers: a.containers_of.is_some(),
        marks,
        resource: a.data_gvr.resource.clone(),
    };

    let mut init_buf: Vec<Arc<Value>> = Vec::new();
    let mut pending: HashSet<StoreKey> = HashSet::new();
    let mut deleted: Vec<StoreKey> = Vec::new();
    let (mut reset, mut dirty_all, mut table_dirty) = (false, false, false);
    let mut last_fetch = Instant::now()
        .checked_sub(TABLE_REFETCH)
        .unwrap_or_else(Instant::now);
    let mut metrics_now: Option<MetricsSet> = None;
    let mut pod_counts = PodCounts::default();
    let mut tick = tokio::time::interval(FLUSH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let passes = |o: &Value| match &a.containers_of {
        Some((ns, name)) => {
            o.pointer("/metadata/name").and_then(Value::as_str) == Some(name)
                && o.pointer("/metadata/namespace").and_then(Value::as_str) == Some(ns)
        }
        None => row_matches(&a.filter, o),
    };

    loop {
        tokio::select! {
                   ev = a.sub.recv_shared() => {
                       let Some(ev) = ev else { break };
                       match ev {
                           SharedEvent::Status(c) => { let _ = a.tx.send(Action::ConnState(c)); }
                           _ if table_mode => table_dirty = true,
                           SharedEvent::Init => init_buf.clear(),
                           SharedEvent::InitApply(o) => if passes(&o) { init_buf.push(o); },
                           SharedEvent::InitDone => {
                               let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                               st.clear();
                               for o in init_buf.drain(..) {
                                   if let Some(k) = store_key(&o) { st.insert(k, o); }
                               }
                               reset = true;
                               // Draw the first rows now, not a flush interval later.
                               tick.reset_immediately();
                           }
                           SharedEvent::Apply(o) => {
                               let Some(k) = store_key(&o) else { continue };
                               let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                               if passes(&o) {
                                   st.insert(k.clone(), o);
                                   pending.insert(k);
                               } else if st.remove(&k).is_some() {
                                   deleted.push(k);
                               }
                           }
                           SharedEvent::Delete(o) => {
                               let Some(k) = store_key(&o) else { continue };
                               let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                               pending.remove(&k);
                               if st.remove(&k).is_some() { deleted.push(k); }
                           }
                       }
                   }
                   marks = marks_changed(&mut a.forwards) => {
                       if let Some((_, old)) = &mut r.marks {
                           *old = marks;
                           dirty_all = true;
                       }
                   }
                   changed = metrics_changed(&mut a.metrics) => {
                       metrics_now = changed;
                       if a.pods.is_some() {
                           pod_counts.fill(metrics_now.get_or_insert_with(MetricsSet::new));
                       }
                       dirty_all = true;
                   }
                   Some(ev) = pod_event(&mut a.pods) => {
                       if pod_counts.apply(&ev) {
                           pod_counts.fill(metrics_now.get_or_insert_with(MetricsSet::new));
                           dirty_all = true;
                       }
                   }
                   _ = tick.tick() => {
                       if table_mode {
                           if table_dirty && last_fetch.elapsed() >= TABLE_REFETCH {
                               table_dirty = false;
                               last_fetch = Instant::now();
                               match fetch_table(&a.client, &a.data_gvr, &a.scope).await {
                                   Ok(t) => {
                                       let rc = RenderCtx { all_namespaces: all_ns, metrics: None };
                                       let rows: Vec<Row> = t.rows.iter()
                                           .filter(|row| a.filter == RowFilter::None || passes(&row.object))
                                           .filter_map(|row| desc.render_table_row(row, &rc))
                                           .map(|row| r.present(row))
                                           .collect();
                                       let _ = a.tx.send(Action::TableDelta(a.view_gvr.clone(), Delta::Reset(rows)));
                                   }
                                   Err(e) => { let _ = a.tx.send(Action::Error(e)); }
                               }
                           }
                           continue;
                       }
                       if !reset && !dirty_all && pending.is_empty() && deleted.is_empty() {
        continue;
        }
                       let started = Instant::now();
                       let st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                       let m = metrics_now.as_ref();
                       if reset || (r.containers && (dirty_all || !pending.is_empty() || !deleted.is_empty())) {
                           let rows = r.rows(st.values(), m);
                           let _ = a.tx.send(Action::TableDelta(a.view_gvr.clone(), Delta::Reset(rows)));
                       } else if dirty_all {
                           let rows = r.rows(st.values(), m);
                           let _ = a.tx.send(Action::TableDelta(a.view_gvr.clone(), Delta::Upsert(rows)));
                       } else {
                           if !pending.is_empty() {
                               let objs: Vec<&Arc<Value>> = pending.iter().filter_map(|k| st.get(k)).collect();
                               let rows = r.rows(objs.into_iter(), m);
                               let _ = a.tx.send(Action::TableDelta(a.view_gvr.clone(), Delta::Upsert(rows)));
                           }
                           if !deleted.is_empty() {
                               let keys = deleted.iter().map(|(ns, n)| {
                                   ObjectKey::new(a.view_gvr.clone(), ns.clone(), n.clone())
                               }).collect();
                               let _ = a.tx.send(Action::TableDelta(a.view_gvr.clone(), Delta::Delete(keys)));
                           }
                       }
                       drop(st);
                       tracing::debug!(
                           target: "profile",
                           reset,
                           all = dirty_all,
                           upserts = pending.len(),
                           deletes = deleted.len(),
                           ms = started.elapsed().as_secs_f64() * 1000.0,
                           "flush"
                       );
                       reset = false;
                       dirty_all = false;
                       pending.clear();
                       deleted.clear();
                   }
               }
    }
}

async fn marks_changed(m: &mut Option<watch::Receiver<Arc<pf::Marks>>>) -> Arc<pf::Marks> {
    let Some(rx) = m else {
        return std::future::pending().await;
    };
    if rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
    rx.borrow_and_update().clone()
}

/// Wait for any poll to answer, then merge what all of them last said.
async fn metrics_changed(subs: &mut [MetricsSubscription]) -> Option<MetricsSet> {
    if subs.is_empty() {
        return std::future::pending().await;
    }
    let waits = subs.iter_mut().map(|sub| {
        Box::pin(async move {
            if sub.rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    });
    futures::future::select_all(waits).await;
    let mut set = MetricsSet::new();
    let mut any = false;
    for sub in subs {
        any |= fill_metrics(&mut set, &sub.rx.borrow_and_update());
    }
    any.then_some(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(name: &str, node: Option<&str>) -> Value {
        json!({"metadata": {"name": name, "namespace": "ns"}, "spec": {"nodeName": node}})
    }

    #[test]
    fn pod_counts_follow_the_watch() {
        let mut c = PodCounts::default();
        assert!(c.apply(&WatchEvent::InitApply(pod("a", Some("n1")))));
        assert!(c.apply(&WatchEvent::InitApply(pod("b", Some("n1")))));
        assert!(c.apply(&WatchEvent::InitApply(pod("c", Some("n2")))));
        assert!(
            !c.apply(&WatchEvent::InitApply(pod("p", None))),
            "pending pod"
        );
        let mut set = MetricsSet::new();
        c.fill(&mut set);
        assert_eq!(set.node_pod_count("n1"), Some(2));
        assert_eq!(set.node_pod_count("n2"), Some(1));
        // Rescheduled / updated twice: no double count.
        assert!(!c.apply(&WatchEvent::Apply(pod("a", Some("n1")))));
        assert!(c.apply(&WatchEvent::Apply(pod("c", Some("n1")))));
        assert!(c.apply(&WatchEvent::Delete(pod("b", Some("n1")))));
        c.fill(&mut set);
        assert_eq!(set.node_pod_count("n1"), Some(2));
        assert_eq!(set.node_pod_count("n2"), Some(0), "drained node shows 0");
    }

    #[test]
    fn nodes_view_renders_pod_counts() {
        let reg = Registry::builtin();
        let d = reg.get(&Gvr::nodes()).expect("nodes descriptor");
        let node = json!({"metadata": {"name": "n1"}, "status": {}});
        let mut set = MetricsSet::new();
        set.set_node_pod_count("n1", 7);
        let rc = RenderCtx {
            all_namespaces: true,
            metrics: Some(&set),
        };
        let row = d.render(&node, &rc).expect("row");
        let cols = d.column_specs(true);
        let i = cols.iter().position(|c| c.name == "PODS").expect("PODS");
        assert_eq!(row.cells[i], k9rs_core::CellValue::Int(7));
    }
}
