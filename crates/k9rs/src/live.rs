//! A live table: one background task per open table view that turns
//! watch events into rendered [`Delta`]s, batched per flush interval.

use k9rs_core::ConnState;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use k9rs_core::{Action, ColumnSpec, Delta, Gvr, Labels, ObjectKey, PackedObject, Row, Scope};
use k9rs_kube::{
    ClusterSession, MetricsClient, MetricsConfig, MetricsState, MetricsSubscription,
    ReflectorManager, SharedEvent, SharedSubscription,
};
use k9rs_resources::{
    DataSource, Descriptor, MetricsBase, MetricsSet, Registry, RenderCtx, descriptor_from_crd,
    node_usage, pod_usage,
};
use k9rs_tui::SortProbe;
use kube::Client;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::cluster::{Listed, TableCache, fetch_tables};
use crate::controller::nav;
use crate::drill::{RowFilter, row_matches};
use crate::event_marks::{self, EventColumn, EventMarks};
use crate::multi::{Namespaces, Watch};
use crate::pf;
use crate::trend::Trend;

/// `(namespace, name)` of a stored object.
pub type StoreKey = (Option<String>, String);
/// The objects a view currently shows (shared with the controller for YAML/drill).
pub type Store = HashMap<StoreKey, Arc<PackedObject>>;

/// Flush interval: deltas are batched per this period.
pub const FLUSH: Duration = Duration::from_millis(50);
/// Rows of a large initial list that are rendered and shown before the rest.
const FIRST_PAINT: usize = 500;
/// Smallest set rendered on several threads (and worth a first paint).
const PARALLEL_MIN: usize = 4_000;
/// How long [`once`] waits for usage metrics.
const METRICS_WAIT: Duration = Duration::from_secs(5);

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
    /// The namespaces to list a server Table in (one per namespace of a
    /// multi-namespace view).
    pub list: Vec<Scope>,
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
    /// The resource may be a custom one: read its columns from the definition
    /// first, then subscribe as they require. [`Self::sub`] is idle until then.
    pub custom: Option<CustomWatch>,
    /// Metrics subscriptions, one per listed namespace (empty when the
    /// descriptor uses none).
    pub metrics: Vec<MetricsSubscription>,
    /// Nodes view only: a full pods watch used to fill the `PODS` column.
    /// A full watch (not metadata-only) is needed because `spec.nodeName` is
    /// not part of object metadata. It lives and dies with the nodes view.
    pub pods: Option<SharedSubscription>,
    /// Objects with recent warnings, for the `EV` column; `None` without it.
    pub warnings: Option<EventMarks>,
    /// Active port-forwards (pods and services get a `PF` column).
    pub forwards: Option<watch::Receiver<Arc<pf::Marks>>>,
    /// Shared object store.
    pub store: Arc<Mutex<Store>>,
    /// Where actions go.
    pub tx: UnboundedSender<Action>,
    /// API client (Table fallback).
    pub client: Client,
    /// The connection's shared server `Table` lists.
    pub tables: Arc<TableCache>,
    /// How the table is sorted, kept current by the view.
    pub sort: SortProbe,
    /// Add the CPU sparkline column (`k9rs.sparklines`, pod tables).
    pub sparklines: bool,
    /// The session's timeline, told of every change the watch sees.
    pub timeline: Option<crate::why_view::SharedTimeline>,
}

/// How to watch a resource that may be a custom one.
pub struct CustomWatch {
    /// The connection's watches.
    pub reflectors: ReflectorManager,
    /// The namespaces to watch.
    pub listed: Namespaces,
}

impl CustomWatch {
    /// The columns of `gvr` from its `CustomResourceDefinition`. `None` when
    /// there is none to be had (a built-in or aggregated API, no right to read
    /// it) or it has a column that cannot be computed here.
    async fn columns(client: &Client, gvr: &Gvr, namespaced: bool) -> Option<Arc<Descriptor>> {
        let name = format!("{}.{}", gvr.resource, gvr.group);
        match k9rs_kube::fetch::get_object(client, &Gvr::crds(), None, &name).await {
            Ok(crd) => descriptor_from_crd(gvr, namespaced, &crd).map(Arc::new),
            Err(e) => {
                tracing::debug!(error = %e, %gvr, "no definition: using the server's Table");
                None
            }
        }
    }
}

fn store_key(obj: &Value) -> Option<StoreKey> {
    let name = obj.pointer("/metadata/name")?.as_str()?.to_owned();
    let ns = obj
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((ns, name))
}

/// The [`StoreKey`] of a stored object.
pub fn packed_key(obj: &PackedObject) -> StoreKey {
    (obj.namespace().map(str::to_owned), obj.name().to_owned())
}

/// The connection state of a view fed by several watches: one that is catching
/// up marks the whole view; refusals and failures show only when no watch is
/// live.
pub(crate) fn combined<'a>(states: impl Iterator<Item = &'a ConnState> + Clone) -> ConnState {
    let lagging =
        |s: &&ConnState| matches!(s, ConnState::Reconnecting { .. } | ConnState::Stale { .. });
    states
        .clone()
        .find(lagging)
        .or_else(|| states.clone().find(|s| **s == ConnState::Live))
        .or_else(|| states.clone().next())
        .cloned()
        .unwrap_or_default()
}

fn present_row(mut row: Row, view_gvr: &Arc<Gvr>) -> Row {
    row.key.gvr = Arc::clone(view_gvr);
    row
}

/// The label maps of the rows rendered so far: the pods of one workload have
/// equal ones, and keep one between them.
#[derive(Default)]
struct LabelPool {
    maps: HashSet<Labels>,
    /// Size at which maps no row holds any more are dropped.
    prune_at: usize,
}

impl LabelPool {
    const MIN_PRUNE: usize = 1024;

    fn share(&mut self, row: &mut Row) {
        if let Some(known) = self.maps.get(&row.labels) {
            row.labels = Arc::clone(known);
            return;
        }
        if self.maps.len() >= self.prune_at.max(Self::MIN_PRUNE) {
            self.maps.retain(|l| Arc::strong_count(l) > 1);
            self.prune_at = self.maps.len() * 2;
        }
        self.maps.insert(Arc::clone(&row.labels));
    }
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
        MetricsState::Pending | MetricsState::Unavailable | MetricsState::Forbidden => {
            return false;
        }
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

    fn apply(&mut self, ev: &SharedEvent) -> bool {
        match ev {
            SharedEvent::Init => {
                let had = !self.node_of.is_empty();
                self.node_of.clear();
                self.counts.values_mut().for_each(|c| *c = 0);
                had
            }
            SharedEvent::InitApply(o) | SharedEvent::Apply(o) => self.set(&o.value(), true),
            SharedEvent::Delete(o) => self.set(o, false),
            SharedEvent::InitDone => true,
            SharedEvent::Status(_) => false,
        }
    }

    fn fill(&self, set: &mut MetricsSet) {
        for (n, c) in &self.counts {
            set.set_node_pod_count(n.clone(), *c);
        }
    }
}

async fn pod_event(p: &mut Option<SharedSubscription>) -> Option<SharedEvent> {
    let Some(sub) = p else {
        return std::future::pending().await;
    };
    let ev = sub.recv_shared().await;
    if ev.is_none() {
        // A closed channel would otherwise be polled in a busy loop.
        *p = None;
    }
    ev
}

#[derive(Clone)]
struct Renderer {
    desc: Arc<Descriptor>,
    view_gvr: Arc<Gvr>,
    labels: Arc<Mutex<LabelPool>>,
    all_ns: bool,
    containers: bool,
    /// Where the `PF` column is, and what to mark in it.
    marks: Option<(pf::PfColumn, Arc<pf::Marks>)>,
    /// The `EV` column, if the table has it.
    events: Option<EventColumn>,
    /// The CPU sparkline column, after `PF` and `EV` are in place.
    trend: Option<Trend>,
    resource: String,
    /// Keep what a metrics poll needs of each object ([`RowCache`]).
    keep_base: bool,
}

/// A row and, for [`RowCache`], what its usage columns are computed from.
type Rendered = (Arc<Row>, Option<MetricsBase>);

impl Renderer {
    fn present(&self, row: Row) -> Row {
        let mut row = present_row(row, &self.view_gvr);
        self.labels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .share(&mut row);
        if let Some((column, marks)) = &self.marks {
            column.fill(&mut row, &self.resource, marks);
        }
        if let Some(events) = &self.events {
            events.fill(&mut row);
        }
        if let Some(trend) = &self.trend {
            trend.fill(&mut row);
        }
        row
    }

    fn render_into(&self, out: &mut Vec<Rendered>, obj: &Value, rc: &RenderCtx<'_>) {
        let mut push = |o: &Value| {
            out.extend(self.desc.render(o, rc).map(|r| {
                let base = self.keep_base.then(|| self.desc.metrics_base(o)).flatten();
                (Arc::new(self.present(r)), base)
            }));
        };
        if self.containers {
            Registry::container_objects(obj).iter().for_each(&mut push);
        } else {
            push(obj);
        }
    }

    /// Render `objs`, splitting large sets over the available cores.
    fn rows(&self, objs: &[Arc<PackedObject>], metrics: Option<&MetricsSet>) -> Vec<Rendered> {
        let rc = RenderCtx {
            all_namespaces: self.all_ns,
            metrics,
        };
        on_all_cores(objs, |part| {
            let mut out = Vec::with_capacity(part.len());
            for o in part {
                self.render_into(&mut out, &o.value(), &rc);
            }
            out
        })
    }

    /// The rows of `objs` whose displayed usage differs from what `cache`
    /// holds, with only the metric cells recomputed. An object is parsed only
    /// if the cache could not keep what its usage columns read.
    fn metric_updates(
        &self,
        objs: &[Arc<PackedObject>],
        metrics: Option<&MetricsSet>,
        cache: &mut RowCache,
    ) -> Vec<Arc<Row>> {
        let rc = RenderCtx {
            all_namespaces: self.all_ns,
            metrics,
        };
        let column = |i| {
            let i = self.marks.as_ref().map_or(i, |(c, _)| c.shifted(i));
            let i = self.events.as_ref().map_or(i, |c| c.shifted(i));
            self.trend.as_ref().map_or(i, |t| t.shifted(i))
        };
        let known: &RowCache = cache;
        let changed = on_all_cores(objs, |part| {
            part.iter()
                .filter_map(|o| {
                    let key = packed_key(o);
                    let (row, base) = known.get(&key)?;
                    let usage = match base {
                        Some(base) => {
                            self.desc
                                .render_metrics_from(o.namespace(), o.name(), base, &rc)
                        }
                        None => self.desc.render_metrics(&o.value(), &rc),
                    };
                    let mut cells: Vec<_> =
                        usage.into_iter().map(|(i, v)| (column(i), v)).collect();
                    if let Some(trend) = &self.trend {
                        cells.push((trend.at(), trend.cell(&key)));
                    }
                    cells.retain(|(i, v)| row.cells.get(*i) != Some(v));
                    (!cells.is_empty()).then_some((key, cells))
                })
                .collect()
        });
        changed
            .into_iter()
            .filter_map(|(key, cells)| {
                let (row, _) = cache.get_mut(&key)?;
                let mut new = Row::clone(row);
                for (i, v) in cells {
                    if let Some(cell) = new.cells.get_mut(i) {
                        *cell = v;
                    }
                }
                *row = Arc::new(new);
                Some(Arc::clone(row))
            })
            .collect()
    }
}

/// `f` over `objs`, a large set split over the available cores; the results
/// keep the order of `objs`.
fn on_all_cores<'a, T: Send>(
    objs: &'a [Arc<PackedObject>],
    f: impl Fn(&'a [Arc<PackedObject>]) -> Vec<T> + Sync,
) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    if threads < 2 || objs.len() < PARALLEL_MIN {
        return f(objs);
    }
    let f = &f;
    std::thread::scope(|s| {
        let parts: Vec<_> = objs
            .chunks(objs.len().div_ceil(threads))
            .map(|part| s.spawn(move || f(part)))
            .collect();
        let mut out = Vec::with_capacity(objs.len());
        for part in parts {
            match part.join() {
                Ok(results) => out.extend(results),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        out
    })
}

/// The rows last sent, kept so that a metrics poll only patches them.
type RowCache = HashMap<StoreKey, Rendered>;

/// Keep `rendered` in `cache`, if there is one, and return the rows.
fn remember(cache: &mut Option<RowCache>, rendered: Vec<Rendered>) -> Vec<Arc<Row>> {
    rendered
        .into_iter()
        .map(|(row, base)| {
            if let Some(cache) = cache {
                let key = (row.key.namespace.clone(), row.key.name.clone());
                cache.insert(key, (Arc::clone(&row), base));
            }
            row
        })
        .collect()
}

impl Renderer {
    /// The [`FIRST_PAINT`] objects that sort first as the table is sorted now
    /// (`sort`: column name and whether descending; `None` is by name): what
    /// its first screen will show. By name nothing is parsed; otherwise only
    /// the sort column is computed. The objects are partitioned rather than
    /// sorted.
    fn first_screen(
        &self,
        objs: &[Arc<PackedObject>],
        sort: Option<&(String, bool)>,
        metrics: Option<&MetricsSet>,
    ) -> Vec<Arc<PackedObject>> {
        if objs.len() <= FIRST_PAINT {
            return objs.to_vec();
        }
        let columns = self.desc.column_specs(self.all_ns);
        let find = |name: &str| {
            columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
        };
        let by_name = find("NAME");
        // A column the descriptor does not have (`PF`) falls back to the name.
        let (column, descending) = sort
            .and_then(|(name, desc)| Some((find(name)?, *desc)))
            .unwrap_or_else(|| (by_name.unwrap_or(0), false));
        if by_name.is_none_or(|n| n == column) {
            let keyed = objs
                .iter()
                .map(|o| ((o.name(), o.namespace()), o))
                .collect();
            return first_by(keyed, |a, b| {
                let name = a.0.cmp(b.0);
                let name = if descending { name.reverse() } else { name };
                name.then_with(|| a.1.cmp(&b.1))
            });
        }
        let rc = RenderCtx {
            all_namespaces: self.all_ns,
            metrics,
        };
        let keyed = on_all_cores(objs, |part| {
            part.iter()
                .filter_map(|o| {
                    let row = self.desc.render_column(&o.value(), column, &rc)?;
                    Some((row, o))
                })
                .collect()
        });
        first_by(keyed, |a: &Row, b| a.sort_cmp(b, 0, descending))
    }
}

/// The objects of the [`FIRST_PAINT`] smallest keys.
fn first_by<K>(
    mut keyed: Vec<(K, &Arc<PackedObject>)>,
    cmp: impl Fn(&K, &K) -> std::cmp::Ordering,
) -> Vec<Arc<PackedObject>> {
    if keyed.len() > FIRST_PAINT {
        keyed.select_nth_unstable_by(FIRST_PAINT, |a, b| cmp(&a.0, &b.0));
        keyed.truncate(FIRST_PAINT);
    }
    keyed.into_iter().map(|(_, o)| Arc::clone(o)).collect()
}

/// May `gvr` be a custom resource whose definition has its columns? Custom
/// resources have a group with a dot in it.
pub(crate) fn may_be_custom(desc: Option<&Descriptor>, gvr: &Gvr) -> bool {
    desc.is_none() && gvr.group.contains('.')
}

/// How the rows of a table of `desc` restricted by `filter` are got: whether
/// from the server's `Table`, what is tested here, and the field selector the
/// server has to apply.
///
/// Rows come from the server's Table for kinds without a descriptor, and for
/// those whose columns need bodies that are not downloaded. So do those of a
/// field selector on fields that are not downloaded either: the server applies
/// it to the list.
fn row_source(desc: Option<&Descriptor>, filter: &RowFilter) -> (bool, RowFilter, String) {
    let (local, server_fields) = filter.split_server_fields();
    let table_mode = match desc.map(Descriptor::source) {
        None | Some(DataSource::ServerTable) => true,
        Some(DataSource::Metadata) => !server_fields.is_empty(),
        Some(DataSource::Full) => false,
    };
    // Whole objects are tested here, fields and all.
    if table_mode {
        (true, local, server_fields.to_owned())
    } else {
        (false, filter.clone(), String::new())
    }
}

/// Run until the subscription closes (or the task is aborted).
pub async fn run(mut a: LiveArgs) {
    // A custom resource's columns are in its definition: its rows then come
    // from the watch of whole objects, like those of any described kind.
    if let Some(custom) = a.custom.take() {
        a.desc = CustomWatch::columns(&a.client, &a.data_gvr, a.namespaced).await;
        let metadata_only = a.desc.is_none();
        a.sub = nav::watch(
            &custom.reflectors,
            &a.data_gvr,
            &custom.listed,
            metadata_only,
        );
    }
    let (table_mode, local, server_fields) = row_source(a.desc.as_deref(), &a.filter);
    let server_columns = a.desc.is_none();
    let mut table_desc: Option<Arc<Descriptor>> = None;
    if server_columns {
        match fetch_tables(&a.client, &a.data_gvr, &a.list, &server_fields).await {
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
        .filter(|_| pf::has_column(&a.data_gvr))
        .map(|rx| {
            let column = pf::PfColumn::find_or_add(&mut cols);
            (column, rx.borrow_and_update().clone())
        });
    if marks.is_none() {
        a.forwards = None;
    }
    let events = a.warnings.as_ref().map(|_| EventColumn::add(&mut cols));
    let trend = (a.sparklines
        && a.data_gvr == Gvr::pods()
        && a.containers_of.is_none()
        && !a.metrics.is_empty())
    .then(|| Trend::add(&mut cols))
    .flatten();
    let _ = a.tx.send(Action::SetColumns(a.view_gvr.clone(), cols));
    let mut r = Renderer {
        desc: desc.clone(),
        view_gvr: Arc::new(a.view_gvr.clone()),
        labels: Arc::default(),
        all_ns,
        containers: a.containers_of.is_some(),
        marks,
        events,
        trend,
        resource: match &a.containers_of {
            Some((_, pod)) => pf::container_resource(pod),
            None => a.data_gvr.resource.clone(),
        },
        keep_base: false,
    };

    let mut init_buf: Vec<Arc<PackedObject>> = Vec::new();
    let mut pending: HashSet<StoreKey> = HashSet::new();
    let mut deleted: Vec<StoreKey> = Vec::new();
    let (mut reset, mut dirty_all) = (false, false);
    // Table mode: since when the table on screen is out of date.
    let mut stale_since: Option<tokio::time::Instant> = None;
    let table = table_mode.then(|| a.tables.entry(&a.data_gvr, &a.list, &server_fields));
    let mut metrics_now: Option<Arc<MetricsSet>> = None;
    let mut pod_counts = PodCounts::default();
    let mut metrics_dirty = false;
    let mut told_denied = false;
    // A relist must not shrink a table already on screen: the view would drop
    // the marks and the cursor of the rows missing from a first screen.
    let mut painted = false;
    let mut cache: Option<RowCache> =
        (!a.metrics.is_empty() && a.pods.is_none() && !r.containers).then(HashMap::new);
    r.keep_base = cache.is_some();
    let mut tick = tokio::time::interval(FLUSH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let passes = |o: &Value| match &a.containers_of {
        Some((ns, name)) => {
            o.pointer("/metadata/name").and_then(Value::as_str) == Some(name)
                && o.pointer("/metadata/namespace").and_then(Value::as_str) == Some(ns)
        }
        None => row_matches(&local, o),
    };
    // Parses only when there is something to test.
    let shown = |o: &PackedObject| {
        (a.containers_of.is_none() && local == RowFilter::None) || passes(&o.value())
    };

    loop {
        tokio::select! {
            ev = a.sub.recv() => {
                let Some(ev) = ev else { break };
                if table_mode && !matches!(ev, SharedEvent::Status(_) | SharedEvent::Init | SharedEvent::InitApply(_)) {
                    stale_since = Some(tokio::time::Instant::now());
                }
                match ev {
                    SharedEvent::Status(c) => { let _ = a.tx.send(Action::ViewConn(a.view_gvr.clone(), c)); }
                    SharedEvent::Init => init_buf.clear(),
                    SharedEvent::InitApply(o) => if shown(&o) { init_buf.push(o); },
                    SharedEvent::InitDone => {
                        let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                        st.clear();
                        for o in init_buf.drain(..) {
                            st.insert(packed_key(&o), o);
                        }
                        reset = true;
                        // Draw the first rows now, not a flush interval later.
                        tick.reset_immediately();
                    }
                    SharedEvent::Apply(o) => {
                        let k = packed_key(&o);
                        let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                        if shown(&o) {
                            let prev = st.insert(k.clone(), Arc::clone(&o));
                            drop(st);
                            pending.insert(k);
                            if let Some(t) = &a.timeline {
                                t.saw(&a.data_gvr, prev.as_deref(), &o);
                            }
                        } else if st.remove(&k).is_some() {
                            deleted.push(k);
                        }
                    }
                    SharedEvent::Delete(o) => {
                        let Some(k) = store_key(&o) else { continue };
                        let mut st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                        pending.remove(&k);
                        if st.remove(&k).is_some() {
                            drop(st);
                            deleted.push(k);
                            if let Some(t) = &a.timeline {
                                t.gone(&a.data_gvr, &o);
                            }
                        }
                    }
                }
            }
            marks = marks_changed(&mut a.forwards) => {
                if let Some((_, old)) = &mut r.marks {
                    *old = marks;
                    dirty_all = true;
                }
            }
            marked = event_marks::changed(&mut a.warnings) => {
                if let Some(column) = &mut r.events {
                    // Only the rows whose mark flips are sent again.
                    let st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                    pending.extend(
                        column
                            .marked
                            .symmetric_difference(&marked)
                            .filter(|k| st.contains_key(*k))
                            .cloned(),
                    );
                    column.marked = marked;
                }
            }
            changed = metrics_changed(&mut a.metrics) => {
                metrics_now = changed.map(Arc::new);
                if !told_denied
                    && let Some(why) = metrics_denied(&a.metrics, &a.data_gvr.resource)
                {
                    told_denied = true;
                    let _ = a.tx.send(Action::Error(why));
                }
                if let (Some(trend), Some(metrics)) = (&mut r.trend, &metrics_now) {
                    let st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                    trend.record(st.keys(), metrics);
                }
                if a.pods.is_some() {
                    pod_counts.fill(Arc::make_mut(metrics_now.get_or_insert_default()));
                }
                if cache.is_some() {
                    metrics_dirty = true;
                } else {
                    dirty_all = true;
                }
            }
            Some(ev) = pod_event(&mut a.pods) => {
                if pod_counts.apply(&ev) {
                    pod_counts.fill(Arc::make_mut(metrics_now.get_or_insert_default()));
                    dirty_all = true;
                }
            }
            _ = tick.tick() => {
                if let Some(table) = &table {
                    // The watch keeps the store (identities only); any change
                    // to it makes the Table worth listing again.
                    reset = false;
                    pending.clear();
                    deleted.clear();
                    let Some(since) = stale_since else { continue };
                    let list = || fetch_tables(&a.client, &a.data_gvr, &a.list, &server_fields);
                    let t = match table.get(since, !painted, list).await {
                        Listed::Later => continue,
                        Listed::Stale(t) => t,
                        Listed::Fresh(Ok(t)) => {
                            stale_since = None;
                            t
                        }
                        Listed::Fresh(Err(e)) => {
                            stale_since = None;
                            let _ = a.tx.send(Action::Error(e));
                            continue;
                        }
                    };
                    let bound = (!server_columns)
                        .then(|| desc.with_server_cells(&t.column_definitions));
                    let desc = bound.as_ref().unwrap_or(&desc);
                    let rc = RenderCtx { all_namespaces: all_ns, metrics: None };
                    let rows: Vec<Arc<Row>> = t.rows.iter()
                        .filter(|row| local == RowFilter::None || passes(&row.object))
                        .filter_map(|row| desc.render_table_row(row, &rc))
                        .map(|row| Arc::new(r.present(row)))
                        .collect();
                    let _ = a.tx.send(Action::TableDelta(a.view_gvr.clone(), Delta::Reset(rows)));
                    painted = true;
                    continue;
                }
                if !reset && !dirty_all && !metrics_dirty && pending.is_empty() && deleted.is_empty() {
                    continue;
                }
                let started = Instant::now();
                let whole = reset || dirty_all
                    || (r.containers && !(pending.is_empty() && deleted.is_empty()));
                // Only take `Arc`s under the lock: rendering must not
                // block the controller's reads of the store.
                let (all, changed): (Vec<Arc<PackedObject>>, Vec<Arc<PackedObject>>) = {
                    let st = a.store.lock().unwrap_or_else(PoisonError::into_inner);
                    // Recreated since it was deleted: it is updated instead,
                    // which also keeps the cursor and the mark on it.
                    deleted.retain(|k| !st.contains_key(k));
                    let all = if whole || metrics_dirty {
                        st.values().cloned().collect()
                    } else {
                        Vec::new()
                    };
                    let changed = if whole {
                        Vec::new()
                    } else {
                        pending.iter().filter_map(|k| st.get(k)).cloned().collect()
                    };
                    (all, changed)
                };
                let m = metrics_now.as_deref();
                let send = |delta| {
                    let _ = a.tx.send(Action::TableDelta(a.view_gvr.clone(), delta));
                };
                if whole {
                    let large = !r.containers && all.len() >= PARALLEL_MIN;
                    let first_paint = reset && !painted && large;
                    let rows = if reset && large {
                        if first_paint {
                            let sort = a.sort.lock().unwrap_or_else(PoisonError::into_inner).clone();
                            let first = r.first_screen(&all, sort.as_ref(), m);
                            send(Delta::Reset(remember(&mut None, r.rows(&first, m))));
                        }
                        // Off the runtime's workers: blocking one here can hold
                        // back the timer that draws the frame just sent.
                        let (renderer, metrics) = (r.clone(), metrics_now.clone());
                        let objs = all.clone();
                        let full = tokio::task::spawn_blocking(move || {
                            renderer.rows(&objs, metrics.as_deref())
                        });
                        match full.await {
                            Ok(rows) => rows,
                            Err(e) => std::panic::resume_unwind(e.into_panic()),
                        }
                    } else {
                        r.rows(&all, m)
                    };
                    if let Some(cache) = &mut cache {
                        cache.clear();
                    }
                    let rows = remember(&mut cache, rows);
                    if reset || r.containers {
                        send(Delta::Reset(rows));
                    } else {
                        send(Delta::Upsert(rows));
                        send_deleted(&send, &a.view_gvr, &deleted);
                    }
                } else {
                    if let Some(cache) = &mut cache {
                        for k in &deleted {
                            cache.remove(k);
                        }
                    }
                    let mut rows = remember(&mut cache, r.rows(&changed, m));
                    // After the changed rows are cached, so they compare equal.
                    // Off the runtime's workers: every row is looked at.
                    if metrics_dirty && let Some(mut known) = cache.take() {
                        let (renderer, metrics) = (r.clone(), metrics_now.clone());
                        let objs = all.clone();
                        let patch = tokio::task::spawn_blocking(move || {
                            let rows = renderer.metric_updates(&objs, metrics.as_deref(), &mut known);
                            (rows, known)
                        });
                        match patch.await {
                            Ok((patched, known)) => {
                                rows.extend(patched);
                                cache = Some(known);
                            }
                            Err(e) => std::panic::resume_unwind(e.into_panic()),
                        }
                    }
                    if !rows.is_empty() {
                        send(Delta::Upsert(rows));
                    }
                    send_deleted(&send, &a.view_gvr, &deleted);
                }
                tracing::debug!(
                    target: "profile",
                    reset,
                    all = dirty_all,
                    metrics = metrics_dirty,
                    rows = all.len(),
                    upserts = pending.len(),
                    deletes = deleted.len(),
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    at_us = jiff::Timestamp::now().as_microsecond(),
                    "flush"
                );
                painted |= reset;
                reset = false;
                dirty_all = false;
                metrics_dirty = false;
                pending.clear();
                deleted.clear();
            }
        }
    }
}

/// Tell the table `view` which rows are gone.
fn send_deleted(send: &impl Fn(Delta), view: &Gvr, deleted: &[StoreKey]) {
    if deleted.is_empty() {
        return;
    }
    let keys = deleted
        .iter()
        .map(|(ns, n)| ObjectKey::new(view.clone(), ns.clone(), n.clone()))
        .collect();
    send(Delta::Delete(keys));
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
/// What to say when RBAC refuses a usage poll of `subs`.
pub(crate) fn metrics_denied(subs: &[MetricsSubscription], resource: &str) -> Option<String> {
    subs.iter()
        .any(|s| matches!(*s.rx.borrow(), MetricsState::Forbidden))
        .then(|| format!("RBAC: you may not list {resource}.metrics.k8s.io; CPU and MEM are empty"))
}

pub(crate) async fn metrics_changed(subs: &mut [MetricsSubscription]) -> Option<MetricsSet> {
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

// A one-shot table for `--snapshot`. Idea from sofka (https://github.com/nklmilojevic/sofka, src/snapshot.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

/// What [`once`] lists: one table as it is now.
pub(crate) struct Once<'a> {
    /// The connection.
    pub session: &'a ClusterSession,
    /// The kind.
    pub gvr: Gvr,
    /// The namespaces to list.
    pub listed: Namespaces,
    /// Is the resource namespaced.
    pub namespaced: bool,
    /// Its descriptor, if it has one.
    pub desc: Option<Arc<Descriptor>>,
    /// The restriction of `-l` and `--fields`.
    pub filter: RowFilter,
    /// Fill the `PODS` column of a nodes table.
    pub count_pods: bool,
}

/// Read a watch up to the end of its initial list.
///
/// # Errors
/// The watch is refused, fails or ends first. A server that does not answer is
/// retried for ever: bound this with a timeout.
pub(crate) async fn initial_list(
    watch: &mut Watch,
    mut each: impl FnMut(SharedEvent),
) -> Result<(), String> {
    loop {
        match watch.recv().await {
            Some(SharedEvent::InitDone) => return Ok(()),
            Some(SharedEvent::Status(ConnState::Forbidden(why))) => {
                return Err(format!("forbidden: {why}"));
            }
            Some(SharedEvent::Status(ConnState::Failed(why))) => return Err(why),
            Some(ev) => each(ev),
            None => return Err("the watch ended".to_owned()),
        }
    }
}

/// The columns and (unsorted) rows a table view of `o` would first show, as
/// [`run`] gets them, without the marks of a running UI (`EV`, port-forwards,
/// sparklines).
///
/// # Errors
/// The list or watch fails; see also [`initial_list`] about timeouts.
pub(crate) async fn once(o: Once<'_>) -> Result<(Vec<ColumnSpec>, Vec<Row>), String> {
    let client = o.session.client();
    let mut desc = o.desc;
    if may_be_custom(desc.as_deref(), &o.gvr) {
        desc = CustomWatch::columns(client, &o.gvr, o.namespaced).await;
    }
    let (table_mode, local, server_fields) = row_source(desc.as_deref(), &o.filter);
    let all_ns = matches!(o.listed.covering(), Scope::AllNamespaces) && o.namespaced;
    if table_mode {
        let t = fetch_tables(client, &o.gvr, &o.listed.scopes(), &server_fields).await?;
        let desc = match &desc {
            Some(d) => Arc::new(d.with_server_cells(&t.column_definitions)),
            None => Arc::new(Descriptor::from_table_columns(
                o.gvr.clone(),
                o.namespaced,
                &t.column_definitions,
            )),
        };
        let rc = RenderCtx {
            all_namespaces: all_ns,
            metrics: None,
        };
        let rows = t
            .rows
            .iter()
            .filter(|row| row_matches(&local, &row.object))
            .filter_map(|row| desc.render_table_row(row, &rc))
            .collect();
        return Ok((desc.column_specs(all_ns), rows));
    }
    let Some(desc) = desc else {
        return Err("no columns for this kind".to_owned());
    };
    let reflectors = o.session.reflectors();
    let metadata = desc.source() != DataSource::Full;
    let mut watch = nav::watch(reflectors, &o.gvr, &o.listed, metadata);
    let mut store = Store::new();
    initial_list(&mut watch, |ev| match ev {
        SharedEvent::Init => store.clear(),
        SharedEvent::InitApply(obj) => {
            store.insert(packed_key(&obj), obj);
        }
        _ => {}
    })
    .await?;
    let mut metrics = usage_once(o.session, &desc, &o.gvr, &o.listed).await;
    if o.count_pods && o.gvr.resource == "nodes" {
        let all = Scope::AllNamespaces.into();
        let mut pods = nav::watch(reflectors, &Gvr::pods(), &all, false);
        let mut counts = PodCounts::default();
        // As in the table, the column stays empty if pods cannot be listed.
        if initial_list(&mut pods, |ev| {
            counts.apply(&ev);
        })
        .await
        .is_ok()
        {
            counts.fill(metrics.get_or_insert_default());
        }
    }
    let objects: Vec<Value> = store
        .values()
        .map(|obj| obj.value())
        .filter(|obj| row_matches(&local, obj))
        .collect();
    let rc = RenderCtx {
        all_namespaces: all_ns,
        metrics: metrics.as_ref(),
    };
    Ok((desc.column_specs(all_ns), desc.render_all(&objects, &rc)))
}

/// One poll of the usage metrics `desc` shows, if any.
async fn usage_once(
    session: &ClusterSession,
    desc: &Descriptor,
    gvr: &Gvr,
    listed: &Namespaces,
) -> Option<MetricsSet> {
    let client = MetricsClient::new(session.client().clone(), MetricsConfig::default());
    client.set_fallback_namespaces(crate::degraded::candidates(
        listed,
        session.default_namespace(),
        &[],
    ));
    let mut subs = nav::metrics(&client, Some(desc), gvr, listed);
    let mut set = MetricsSet::new();
    let mut any = false;
    for sub in &mut subs {
        let answered = |s: &MetricsState| !matches!(s, MetricsState::Pending);
        // A slow metrics server leaves the usage columns empty.
        let wait = tokio::time::timeout(METRICS_WAIT, sub.rx.wait_for(answered));
        if let Ok(Ok(state)) = wait.await {
            any |= fill_metrics(&mut set, &state);
        }
    }
    any.then_some(set)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_lagging_watch_marks_a_mixed_view_and_a_refused_one_does_not() {
        use k9rs_core::ConnState::{Connecting, Forbidden, Live, Reconnecting};
        let of = |s: &[k9rs_core::ConnState]| super::combined(s.iter());
        let lagging = Reconnecting { attempt: 2 };
        assert_eq!(of(&[Live, lagging.clone()]), lagging);
        assert_eq!(of(&[Forbidden("no".into()), Live]), Live);
        assert_eq!(of(&[Connecting, Live]), Live);
        assert_eq!(of(&[Forbidden("no".into())]), Forbidden("no".into()));
    }

    use super::*;
    use serde_json::json;

    fn pod(name: &str, node: Option<&str>) -> Value {
        json!({"metadata": {"name": name, "namespace": "ns"}, "spec": {"nodeName": node}})
    }

    /// A live table of all pods, fed by `rx`, reporting to `tx`.
    fn pods_args(
        rx: tokio::sync::mpsc::UnboundedReceiver<SharedEvent>,
        tx: tokio::sync::mpsc::UnboundedSender<Action>,
        forwards: Option<watch::Receiver<Arc<pf::Marks>>>,
    ) -> LiveArgs {
        let desc = Registry::builtin().get(&Gvr::pods()).expect("pods").clone();
        LiveArgs {
            view_gvr: Gvr::pods(),
            data_gvr: Gvr::pods(),
            scope: Scope::AllNamespaces,
            list: vec![Scope::AllNamespaces],
            namespaced: true,
            desc: Some(Arc::new(desc)),
            filter: RowFilter::None,
            containers_of: None,
            sub: Watch::Merged(rx, TaskGuard(tokio::spawn(async {}))),
            custom: None,
            metrics: Vec::new(),
            pods: None,
            warnings: None,
            forwards,
            store: Arc::default(),
            tx,
            client: k9rs_testkit::fake_api::mock_client().0,
            tables: Arc::default(),
            sort: SortProbe::default(),
            sparklines: false,
            timeline: None,
        }
    }

    #[tokio::test]
    async fn only_the_first_sync_of_a_large_list_is_partial() {
        let (events, rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, mut actions) = tokio::sync::mpsc::unbounded_channel();
        let task = TaskGuard(tokio::spawn(run(pods_args(rx, tx, None))));
        let list = || {
            let objs = (0..PARALLEL_MIN).map(|i| shared_pod(&format!("p{i:05}"), "ns"));
            std::iter::once(SharedEvent::Init)
                .chain(objs.map(SharedEvent::InitApply))
                .chain([SharedEvent::InitDone])
        };
        let mut sizes = Vec::new();
        for resets in [2, 1] {
            list().for_each(|e| events.send(e).expect("running"));
            let mut seen = 0;
            while seen < resets {
                let action = tokio::time::timeout(Duration::from_mins(1), actions.recv());
                if let Some(Action::TableDelta(_, Delta::Reset(rows))) =
                    action.await.expect("a reset in time")
                {
                    sizes.push(rows.len());
                    seen += 1;
                }
            }
        }
        assert_eq!(sizes, [FIRST_PAINT, PARALLEL_MIN, PARALLEL_MIN]);
        drop(task);
    }

    /// What a table shows once the flush after `events` has arrived.
    async fn after_a_flush(events: Vec<SharedEvent>, marks_change: bool) -> Vec<String> {
        let (tx_events, rx) = tokio::sync::mpsc::unbounded_channel();
        let (tx, mut actions) = tokio::sync::mpsc::unbounded_channel();
        let (marks, marks_rx) = watch::channel(Arc::new(pf::Marks::default()));
        let _task = TaskGuard(tokio::spawn(run(pods_args(rx, tx, Some(marks_rx)))));
        let send = |e| tx_events.send(e).expect("running");
        send(SharedEvent::Init);
        send(SharedEvent::InitApply(shared_pod("web", "ns")));
        send(SharedEvent::InitApply(shared_pod("old", "ns")));
        send(SharedEvent::InitDone);
        let mut shown = std::collections::BTreeSet::new();
        let mut flushes = 0;
        let mut events = Some(events);
        loop {
            let wait = Duration::from_millis(if flushes == 0 { 30_000 } else { 500 });
            let Ok(action) = tokio::time::timeout(wait, actions.recv()).await else {
                break;
            };
            match action.expect("running") {
                Action::TableDelta(_, Delta::Reset(rows)) => {
                    shown = rows.iter().map(|r| r.key.name.clone()).collect();
                }
                Action::TableDelta(_, Delta::Upsert(rows)) => {
                    shown.extend(rows.iter().map(|r| r.key.name.clone()));
                }
                Action::TableDelta(_, Delta::Delete(keys)) => {
                    for k in keys {
                        shown.remove(&k.name);
                    }
                }
                _ => continue,
            }
            flushes += 1;
            // All at once, so that one flush sees them.
            if let Some(events) = events.take() {
                if marks_change {
                    marks.send(Arc::default()).expect("watched");
                }
                events.into_iter().for_each(send);
            }
        }
        shown.into_iter().collect()
    }

    #[tokio::test]
    async fn deletions_and_recreations_within_one_flush_keep_their_order() {
        let gone = |name: &str| SharedEvent::Delete(pod(name, None));
        let back = |name: &str| SharedEvent::Apply(shared_pod(name, "ns"));
        let recreated = vec![back("web"), gone("web"), back("web"), gone("old")];
        assert_eq!(after_a_flush(recreated, false).await, ["web"]);
        // Also in the flush that renders every row again.
        assert_eq!(after_a_flush(vec![gone("old")], true).await, ["web"]);
    }

    #[test]
    fn the_first_screen_follows_the_sort() {
        let registry = Registry::builtin();
        let desc = registry.get(&Gvr::pods()).expect("pods");
        let r = Renderer {
            desc: Arc::new(desc.clone()),
            view_gvr: Arc::new(Gvr::pods()),
            labels: Arc::default(),
            all_ns: true,
            containers: false,
            marks: None,
            events: None,
            trend: None,
            resource: "pods".into(),
            keep_base: true,
        };
        // Names ascend while ages descend: the newest pods are the last names.
        let objs: Vec<Arc<PackedObject>> = (0..FIRST_PAINT * 3)
            .map(|i| {
                Arc::new(PackedObject::new(&json!({"metadata": {
                    "name": format!("p{i:05}"), "namespace": "ns",
                    "creationTimestamp": format!("2026-01-{:02}T{:02}:{:02}:00Z", 1 + i / 1440, i / 60 % 24, i % 60),
                }})).expect("named"))
            })
            .collect();
        let names = |sort: Option<(&str, bool)>| {
            let sort = sort.map(|(c, d)| (c.to_owned(), d));
            let mut names: Vec<String> = r
                .first_screen(&objs, sort.as_ref(), None)
                .iter()
                .map(|o| o.name().to_owned())
                .collect();
            names.sort();
            (
                names.len(),
                names.first().cloned().unwrap_or_default(),
                names.last().cloned().unwrap_or_default(),
            )
        };
        let n = FIRST_PAINT;
        let first = (n, "p00000".to_owned(), format!("p{:05}", n - 1));
        let last = (n, format!("p{:05}", 2 * n), format!("p{:05}", 3 * n - 1));
        assert_eq!(r.first_screen(&objs[..3], None, None).len(), 3);
        assert_eq!(names(None), first);
        assert_eq!(names(Some(("NAME", true))), last);
        // Youngest ages on top is timestamps descending.
        assert_eq!(names(Some(("AGE", true))), last);
        assert_eq!(names(Some(("AGE", false))), first);
        assert_eq!(names(Some(("PF", false))), first);
    }

    #[test]
    fn pod_counts_follow_the_watch() {
        use SharedEvent::{Apply, InitApply};
        let shared = |v: Value| Arc::new(PackedObject::new(&v).expect("named"));
        let mut c = PodCounts::default();
        assert!(c.apply(&InitApply(shared(pod("a", Some("n1"))))));
        assert!(c.apply(&InitApply(shared(pod("b", Some("n1"))))));
        assert!(c.apply(&InitApply(shared(pod("c", Some("n2"))))));
        assert!(!c.apply(&InitApply(shared(pod("p", None)))), "pending pod");
        let mut set = MetricsSet::new();
        c.fill(&mut set);
        assert_eq!(set.node_pod_count("n1"), Some(2));
        assert_eq!(set.node_pod_count("n2"), Some(1));
        // Rescheduled / updated twice: no double count.
        assert!(!c.apply(&Apply(shared(pod("a", Some("n1"))))));
        assert!(c.apply(&Apply(shared(pod("c", Some("n1"))))));
        assert!(c.apply(&SharedEvent::Delete(pod("b", Some("n1")))));
        c.fill(&mut set);
        assert_eq!(set.node_pod_count("n1"), Some(2));
        assert_eq!(set.node_pod_count("n2"), Some(0), "drained node shows 0");
    }

    fn shared_pod(name: &str, ns: &str) -> Arc<PackedObject> {
        let pod = json!({
            "metadata": {"name": name, "namespace": ns},
            "spec": {"containers": [{"name": "c"}]},
        });
        Arc::new(PackedObject::new(&pod).expect("named"))
    }

    #[test]
    fn a_metrics_poll_patches_only_rows_whose_usage_changed() {
        let registry = Registry::builtin();
        let desc = registry.get(&Gvr::pods()).expect("pods descriptor");
        let mut cols = desc.column_specs(true);
        // A PF column shifts the cells behind it, as in a real pods view.
        let column = pf::PfColumn::find_or_add(&mut cols);
        let renderer = Renderer {
            desc: Arc::new(desc.clone()),
            view_gvr: Arc::new(Gvr::pods()),
            labels: Arc::default(),
            all_ns: true,
            containers: false,
            marks: Some((column, Arc::default())),
            events: None,
            trend: None,
            resource: "pods".into(),
            keep_base: true,
        };
        let usage = |a: &str, b: &str| {
            let mut set = MetricsSet::new();
            for (name, cpu) in [("a", a), ("b", b)] {
                let (key, c) = pod_usage(Some("ns".into()), name, [("c", cpu, "1Mi")]);
                set.insert_pod_containers(key, c);
            }
            set
        };
        let objs = [shared_pod("a", "ns"), shared_pod("b", "ns")];
        let (before, after) = (usage("1m", "1m"), usage("1m", "7m"));
        let mut cache = Some(RowCache::new());
        remember(&mut cache, renderer.rows(&objs, Some(&before)));
        let rows = |objs: &[Arc<PackedObject>], m: Option<&MetricsSet>| {
            remember(&mut None, renderer.rows(objs, m))
        };
        let mut cache = cache.expect("cache");
        let updates = renderer.metric_updates(&objs, Some(&before), &mut cache);
        assert!(updates.is_empty(), "{updates:?}");
        let patched = renderer.metric_updates(&objs, Some(&after), &mut cache);
        assert_eq!(patched, rows(&objs[1..], Some(&after)));
        // Metrics going away blanks the cells again.
        let blank = renderer.metric_updates(&objs, None, &mut cache);
        assert_eq!(blank, rows(&objs, None));
    }
}
