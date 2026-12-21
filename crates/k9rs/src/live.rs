//! A live table: one background task per open table view that turns
//! [`WatchEvent`]s into rendered [`Delta`]s, batched per flush interval.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use k9rs_core::{
    Action, CellValue, ColumnKind, ColumnSpec, Delta, Gvr, ObjectKey, Quantity, Row, Scope,
    WatchEvent,
};
use k9rs_kube::{MetricsState, MetricsSubscription, SharedSubscription};
use k9rs_resources::{Descriptor, MetricsSample, MetricsSet, Registry, RenderCtx};
use kube::Client;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

use crate::cluster::fetch_table;
use crate::drill::{RowFilter, row_matches};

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
    /// Watch subscription.
    pub sub: SharedSubscription,
    /// Metrics subscription (only when the descriptor uses metrics).
    pub metrics: Option<MetricsSubscription>,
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

/// Presentation tweak: quantity columns named `CPU…`/`MEM…` become
/// [`ColumnKind::Cpu`]/[`ColumnKind::Memory`] (k9s shows millicores and MiB).
/// Returns the new column specs and the per-column conversion.
pub fn present_columns(cols: Vec<ColumnSpec>) -> (Vec<ColumnSpec>, Vec<Option<ColumnKind>>) {
    let mut conv = Vec::with_capacity(cols.len());
    let cols = cols
        .into_iter()
        .map(|mut c| {
            let to = (c.kind == ColumnKind::Quantity)
                .then(|| {
                    let n = c.name.to_ascii_uppercase();
                    if n.starts_with("CPU") {
                        Some(ColumnKind::Cpu)
                    } else if n.starts_with("MEM") {
                        Some(ColumnKind::Memory)
                    } else {
                        None
                    }
                })
                .flatten();
            if let Some(k) = to {
                c.kind = k;
            }
            conv.push(to);
            c
        })
        .collect();
    (cols, conv)
}

fn present_row(mut row: Row, view_gvr: &Gvr, conv: &[Option<ColumnKind>]) -> Row {
    row.key.gvr = view_gvr.clone();
    for (cell, to) in row.cells.iter_mut().zip(conv) {
        if let (CellValue::Quantity(q), Some(k)) = (&*cell, to) {
            *cell = if *k == ColumnKind::Cpu {
                CellValue::Cpu(*q)
            } else {
                CellValue::Memory(*q)
            };
        }
    }
    row
}

/// Build a [`MetricsSet`] from a poll result.
pub fn metrics_set(state: &MetricsState) -> Option<MetricsSet> {
    let sample = |u: &k9rs_kube::metrics::Usage| MetricsSample {
        cpu: Quantity::parse(&u.cpu).unwrap_or_default(),
        memory: Quantity::parse(&u.memory).unwrap_or_default(),
    };
    let mut set = MetricsSet::new();
    match state {
        MetricsState::Pods(pods) => {
            for p in pods.iter() {
                let key =
                    ObjectKey::new(Gvr::pods(), p.metadata.namespace.clone(), &p.metadata.name);
                set.insert_pod_containers(
                    key,
                    p.containers
                        .iter()
                        .map(|c| (c.name.clone(), sample(&c.usage))),
                );
            }
        }
        MetricsState::Nodes(nodes) => {
            for n in nodes.iter() {
                let key = ObjectKey::new(Gvr::nodes(), None, &n.metadata.name);
                set.insert_object(key, sample(&n.usage));
            }
        }
        MetricsState::Pending | MetricsState::Unavailable => return None,
    }
    Some(set)
}

struct Renderer {
    desc: Arc<Descriptor>,
    view_gvr: Gvr,
    all_ns: bool,
    conv: Vec<Option<ColumnKind>>,
    containers: bool,
}

impl Renderer {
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
        out.into_iter()
            .map(|r| present_row(r, &self.view_gvr, &self.conv))
            .collect()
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
    let all_ns = matches!(a.scope, Scope::AllNamespaces) && a.namespaced;
    let (cols, conv) = present_columns(desc.column_specs(all_ns));
    let _ = a.tx.send(Action::SetColumns(a.view_gvr.clone(), cols));
    let r = Renderer {
        desc: desc.clone(),
        view_gvr: a.view_gvr.clone(),
        all_ns,
        conv,
        containers: a.containers_of.is_some(),
    };

    let mut init_buf: Vec<Arc<Value>> = Vec::new();
    let mut pending: HashSet<StoreKey> = HashSet::new();
    let mut deleted: Vec<StoreKey> = Vec::new();
    let (mut reset, mut dirty_all, mut table_dirty) = (false, false, false);
    let mut last_fetch = Instant::now()
        .checked_sub(TABLE_REFETCH)
        .unwrap_or_else(Instant::now);
    let mut metrics_now: Option<MetricsSet> = None;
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
                   ev = a.sub.rx.recv() => {
                       let Some(ev) = ev else { break };
                       match ev {
                           WatchEvent::Status(c) => { let _ = a.tx.send(Action::ConnState(c)); }
                           _ if table_mode => table_dirty = true,
                           WatchEvent::Init => init_buf.clear(),
                           WatchEvent::InitApply(o) => if passes(&o) { init_buf.push(Arc::new(o)); },
                           WatchEvent::InitDone => {
                               let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                               st.clear();
                               for o in init_buf.drain(..) {
                                   if let Some(k) = store_key(&o) { st.insert(k, o); }
                               }
                               reset = true;
                           }
                           WatchEvent::Apply(o) => {
                               let Some(k) = store_key(&o) else { continue };
                               let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                               if passes(&o) {
                                   st.insert(k.clone(), Arc::new(o));
                                   pending.insert(k);
                               } else if st.remove(&k).is_some() {
                                   deleted.push(k);
                               }
                           }
                           WatchEvent::Delete(o) => {
                               let Some(k) = store_key(&o) else { continue };
                               let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                               pending.remove(&k);
                               if st.remove(&k).is_some() { deleted.push(k); }
                           }
                       }
                   }
                   changed = metrics_changed(&mut a.metrics) => {
                       metrics_now = changed;
                       dirty_all = true;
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
                                           .filter_map(|row| desc.render_table_row(row, &rc))
                                           .map(|row| present_row(row, &a.view_gvr, &r.conv))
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
                       reset = false;
                       dirty_all = false;
                       pending.clear();
                       deleted.clear();
                   }
               }
    }
}

async fn metrics_changed(m: &mut Option<MetricsSubscription>) -> Option<MetricsSet> {
    match m {
        Some(sub) => {
            if sub.rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
            let state = sub.rx.borrow_and_update().clone();
            metrics_set(&state)
        }
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::Align;

    #[test]
    fn cpu_mem_columns_become_typed() {
        let spec = |n: &str, k| ColumnSpec {
            name: n.into(),
            wide: false,
            align: Align::Right,
            kind: k,
        };
        let (cols, conv) = present_columns(vec![
            spec("CPU", ColumnKind::Quantity),
            spec("MEM", ColumnKind::Quantity),
            spec("CAPACITY", ColumnKind::Quantity),
            spec("CPU/RL", ColumnKind::Text),
        ]);
        assert_eq!(cols[0].kind, ColumnKind::Cpu);
        assert_eq!(cols[1].kind, ColumnKind::Memory);
        assert_eq!(cols[2].kind, ColumnKind::Quantity);
        assert_eq!(
            conv,
            [Some(ColumnKind::Cpu), Some(ColumnKind::Memory), None, None]
        );
    }
}
