//! Views over more than one watch: several namespaces merged into one stream,
//! and mixed-kind tables with a `KIND` column.

use crate::live::combined;
use k9rs_core::ConnState;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use futures::stream::{self, BoxStream, SelectAll, StreamExt};
use k9rs_core::json::identity;
use k9rs_core::{
    Action, CellValue, ColumnKind, ColumnSpec, Delta, Gvr, Health, Labels, ObjectKey, PackedObject,
    Row, Scope, Timestamp,
};
use k9rs_kube::{MetricsSubscription, SharedEvent, SharedSubscription};
use k9rs_resources::{Descriptor, MetricsBase, MetricsSet, RenderCtx};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::command::NsArg;
use crate::event_marks::{self, EventColumn, EventMarks, Marked};
use crate::live::{FLUSH, Store, StoreKey, TaskGuard, metrics_changed, metrics_denied, packed_key};

/// Which namespaces a view lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Namespaces {
    /// One namespace, all of them, or a cluster-scoped kind.
    One(Scope),
    /// Two or more namespaces, each watched on its own.
    Many(Vec<String>),
}

impl From<Scope> for Namespaces {
    fn from(s: Scope) -> Self {
        Self::One(s)
    }
}

impl From<NsArg> for Namespaces {
    fn from(a: NsArg) -> Self {
        match a {
            NsArg::All => Self::One(Scope::AllNamespaces),
            NsArg::Named(n) => Self::One(Scope::Namespace(n)),
            NsArg::Many(v) => Self::Many(v),
        }
    }
}

impl Namespaces {
    /// `all`, `ns1` or `ns1,ns2` (also what `state.yaml` stores).
    pub fn label(&self) -> String {
        match self {
            Self::One(Scope::Namespace(n)) => n.clone(),
            Self::One(_) => "all".to_owned(),
            Self::Many(v) => v.join(","),
        }
    }

    /// One watch scope per namespace.
    pub fn scopes(&self) -> Vec<Scope> {
        match self {
            Self::One(s) => vec![s.clone()],
            Self::Many(v) => v.iter().cloned().map(Scope::Namespace).collect(),
        }
    }

    /// The single scope that covers these namespaces (for views that take one).
    pub fn covering(&self) -> Scope {
        match self {
            Self::One(s) => s.clone(),
            Self::Many(_) => Scope::AllNamespaces,
        }
    }
}

/// The events a live view reads.
pub enum Watch {
    /// A single shared subscription.
    One(SharedSubscription),
    /// Several merged by [`Watch::new`].
    Merged(UnboundedReceiver<SharedEvent>, TaskGuard),
}

impl Watch {
    /// One watch for one subscription, a merging task for several.
    pub fn new(mut subs: Vec<SharedSubscription>) -> Self {
        if subs.len() == 1
            && let Some(s) = subs.pop()
        {
            return Self::One(s);
        }
        let (tx, rx) = unbounded_channel();
        let task = tokio::spawn(merge(subs, tx));
        Self::Merged(rx, TaskGuard(task))
    }

    /// A watch of nothing, to stand in until what to watch is known.
    pub fn idle() -> Self {
        Self::Merged(unbounded_channel().1, TaskGuard(tokio::spawn(async {})))
    }

    /// The next event. Objects are the reflector's own (see
    /// [`SharedSubscription::recv_shared`]).
    pub async fn recv(&mut self) -> Option<SharedEvent> {
        match self {
            Self::One(s) => s.recv_shared().await,
            Self::Merged(rx, _) => rx.recv().await,
        }
    }
}

fn events(sub: SharedSubscription) -> BoxStream<'static, SharedEvent> {
    stream::unfold(
        sub,
        |mut s| async move { s.recv_shared().await.map(|e| (e, s)) },
    )
    .boxed()
}

/// Tag each subscription's events with its index and interleave them.
fn tagged(subs: Vec<SharedSubscription>) -> SelectAll<BoxStream<'static, (usize, SharedEvent)>> {
    stream::select_all(
        subs.into_iter()
            .enumerate()
            .map(|(i, s)| events(s).map(move |e| (i, e)).boxed()),
    )
}

/// Turns the events of several sources into those of one. A source that relists
/// becomes `Apply`s plus `Delete`s of what vanished, so it never resets the
/// others, and one that never syncs (forbidden namespace) does not block them.
#[derive(Default)]
struct Merge {
    buffers: HashMap<usize, Vec<Arc<PackedObject>>>,
    known: HashMap<usize, HashSet<StoreKey>>,
    started: bool,
}

impl Merge {
    fn push(&mut self, source: usize, ev: SharedEvent) -> Vec<SharedEvent> {
        match ev {
            SharedEvent::Init => {
                self.buffers.insert(source, Vec::new());
                Vec::new()
            }
            SharedEvent::InitApply(o) => {
                self.buffers.entry(source).or_default().push(o);
                Vec::new()
            }
            SharedEvent::InitDone => {
                let objs = self.buffers.remove(&source).unwrap_or_default();
                let new: HashSet<StoreKey> = objs.iter().map(|o| packed_key(o)).collect();
                let old = self.known.insert(source, new.clone()).unwrap_or_default();
                if !self.started {
                    self.started = true;
                    return std::iter::once(SharedEvent::Init)
                        .chain(objs.into_iter().map(SharedEvent::InitApply))
                        .chain([SharedEvent::InitDone])
                        .collect();
                }
                old.difference(&new)
                    .map(|(ns, name)| {
                        SharedEvent::Delete(json!({"metadata": {"name": name, "namespace": ns}}))
                    })
                    .chain(objs.into_iter().map(SharedEvent::Apply))
                    .collect()
            }
            SharedEvent::Apply(o) => {
                self.known.entry(source).or_default().insert(packed_key(&o));
                vec![SharedEvent::Apply(o)]
            }
            SharedEvent::Delete(o) => {
                if let Some(k) = identity(&o) {
                    self.known.entry(source).or_default().remove(&k);
                }
                vec![SharedEvent::Delete(o)]
            }
            status @ SharedEvent::Status(_) => vec![status],
        }
    }
}

async fn merge(subs: Vec<SharedSubscription>, tx: UnboundedSender<SharedEvent>) {
    let mut all = tagged(subs);
    let mut state = Merge::default();
    while let Some((i, ev)) = all.next().await {
        for out in state.push(i, ev) {
            if tx.send(out).is_err() {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------- mixed kinds

/// The columns of a mixed table; [`USAGE`] goes before `AGE` when a kind with
/// usage metrics (pods, nodes) is in it.
const COLUMNS: [&str; 6] = ["NAMESPACE", "NAME", "KIND", "READY", "STATUS", "AGE"];

/// The usage columns.
const USAGE: [&str; 2] = ["CPU", "MEM"];

/// The key gvr of a row of kind `real` in the view `view`: it keeps a
/// deployment and a service of the same name apart.
pub(crate) fn row_gvr(view: &Gvr, real: &Gvr) -> Gvr {
    Gvr::new(view.group.clone(), real.to_string(), view.resource.clone())
}

/// A row key as the controller takes it: `ns/name`, prefixed by `<gvr>|` for
/// rows of a mixed view.
pub fn row_ref(view: Option<&Gvr>, key: &ObjectKey) -> String {
    match view.and_then(|v| row_kind(v, key)) {
        Some(kind) => format!("{kind}|{key}"),
        None => key.to_string(),
    }
}

/// The kind (`group/version/resource`) of a row of the mixed view `view`.
pub fn row_kind<'a>(view: &Gvr, key: &'a ObjectKey) -> Option<&'a str> {
    (key.gvr.group == view.group && key.gvr.version != view.version)
        .then_some(key.gvr.version.as_str())
}

/// One kind of a mixed view.
pub struct Source {
    /// The resource.
    pub gvr: Gvr,
    /// What the `KIND` column says.
    pub kind: String,
    /// Renders status columns; kinds without one show name and age only.
    pub desc: Option<Arc<Descriptor>>,
    /// Its events (all namespaces of the view).
    pub watch: Watch,
    /// The objects shown, shared with the controller.
    pub store: Arc<Mutex<Store>>,
    /// Usage polls of this kind; empty for kinds without metrics.
    pub metrics: Vec<MetricsSubscription>,
    /// Its objects with recent warnings; `None` without the `EV` column.
    pub warnings: Option<EventMarks>,
}

/// Whether the rows of a kind need whole objects in a mixed table; without a
/// descriptor, or for kinds that show nothing but metadata there (secrets,
/// config maps), a metadata-only watch is enough.
pub fn needs_objects(desc: Option<&Descriptor>) -> bool {
    desc.is_some_and(|d| {
        d.uses_metrics() || d.needs_body(&["READY", "COMPLETIONS", "STATUS", "AGE"])
    })
}

/// The column specs of a mixed table; `usage` are the descriptors' own specs of
/// the usage columns.
fn columns(usage: &[ColumnSpec]) -> Vec<ColumnSpec> {
    let mut cols: Vec<ColumnSpec> = COLUMNS
        .iter()
        .map(|name| {
            let mut c = ColumnSpec::text(*name);
            if *name == "AGE" {
                c.kind = ColumnKind::Timestamp;
            }
            c
        })
        .collect();
    let age = cols.len() - 1;
    cols.splice(age..age, usage.iter().cloned());
    cols
}

/// The usage columns of the first descriptor that has them.
fn usage_columns<'a>(descs: impl Iterator<Item = &'a Descriptor>) -> Vec<ColumnSpec> {
    for d in descs {
        let specs = d.column_specs(true);
        let found: Vec<ColumnSpec> = USAGE
            .iter()
            .filter_map(|name| specs.iter().find(|c| c.name == *name).cloned())
            .collect();
        if found.len() == USAGE.len() {
            return found;
        }
    }
    Vec::new()
}

/// How the objects of one kind become rows.
struct Renderer {
    /// The resource.
    gvr: Gvr,
    /// The gvr of this kind's row keys (see [`row_gvr`]).
    row_gvr: Arc<Gvr>,
    kind: String,
    desc: Option<Arc<Descriptor>>,
    /// The table has the usage columns.
    usage: bool,
    /// The `EV` column, if the table has it, and what to mark in it.
    events: Option<EventColumn>,
    metrics: Option<MetricsSet>,
}

impl Renderer {
    /// Project the descriptor row of `obj` onto the common columns.
    fn row(&self, obj: &Value) -> Option<Row> {
        let (ns, name) = identity(obj)?;
        let rc = RenderCtx {
            all_namespaces: true,
            metrics: self.metrics.as_ref(),
        };
        let rendered = self
            .desc
            .as_deref()
            .and_then(|d| Some((d.column_specs(true), d.render(obj, &rc)?)));
        let cell = |wanted: &str| {
            let (cols, row) = rendered.as_ref()?;
            let i = cols.iter().position(|c| c.name == wanted)?;
            row.cells.get(i).cloned()
        };
        let age = cell("AGE").unwrap_or_else(|| {
            obj.pointer("/metadata/creationTimestamp")
                .and_then(Value::as_str)
                .and_then(|t| t.parse::<Timestamp>().ok())
                .map_or(CellValue::Missing, CellValue::Timestamp)
        });
        let mut cells = vec![
            ns.clone().map_or(CellValue::Missing, CellValue::Text),
            CellValue::Text(name.clone()),
            CellValue::Text(self.kind.clone()),
            cell("READY")
                .or_else(|| cell("COMPLETIONS"))
                .unwrap_or(CellValue::Missing),
            cell("STATUS").unwrap_or(CellValue::Missing),
        ];
        if self.usage {
            cells.extend(USAGE.map(|c| cell(c).unwrap_or(CellValue::Missing)));
        }
        cells.push(age);
        let (health, labels) = rendered.map_or_else(
            || (Health::Unknown, Labels::default()),
            |(_, r)| (r.health, r.labels),
        );
        let mut row = Row {
            key: ObjectKey::new(Arc::clone(&self.row_gvr), ns, name),
            cells,
            health,
            labels,
        };
        if let Some(events) = &self.events {
            events.fill(&mut row);
        }
        Some(row)
    }

    /// `row` of the object `at` with the usage of the last poll, computed
    /// from `base`.
    fn patched(&self, at: &StoreKey, row: &Row, base: &MetricsBase) -> Option<Row> {
        let desc = self.desc.as_deref()?;
        let rc = RenderCtx {
            all_namespaces: true,
            metrics: self.metrics.as_ref(),
        };
        let cells = desc.render_metrics_from(at.0.as_deref(), &at.1, base, &rc);
        let columns = desc.column_specs(true);
        let mut row = row.clone();
        for (i, name) in USAGE.iter().enumerate() {
            let value = cells
                .iter()
                .find(|(c, _)| columns.get(*c).is_some_and(|c| c.name == *name))
                .map_or(CellValue::Missing, |(_, v)| v.clone());
            // The usage columns sit before `AGE`, the last one.
            let cell = row.cells.len().checked_sub(1 + USAGE.len() - i)?;
            *row.cells.get_mut(cell)? = value;
        }
        Some(row)
    }

    fn key(&self, (ns, name): &StoreKey) -> ObjectKey {
        ObjectKey::new(Arc::clone(&self.row_gvr), ns.clone(), name.clone())
    }
}

/// What has happened to one kind since the last flush.
#[derive(Default)]
struct Pending {
    /// A relist is being collected.
    buffer: Vec<Arc<PackedObject>>,
    upserts: HashSet<StoreKey>,
    deletes: HashSet<StoreKey>,
    /// The metrics changed: any row may have.
    usage: bool,
    /// The rows last sent (kinds with metrics only), to send what a poll
    /// changed and no more; with what their usage is computed from, so that a
    /// poll parses nothing.
    sent: HashMap<StoreKey, (Row, Option<MetricsBase>)>,
}

struct Kind {
    renderer: Renderer,
    store: Arc<Mutex<Store>>,
    /// Keep [`Pending::sent`].
    polled: bool,
    pending: Pending,
    /// The state of this kind's watch.
    conn: ConnState,
}

impl Kind {
    /// Note one watch event.
    fn apply(&mut self, ev: SharedEvent) {
        let p = &mut self.pending;
        let mut st = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        match ev {
            SharedEvent::Status(_) => {}
            SharedEvent::Init => p.buffer.clear(),
            SharedEvent::InitApply(o) => p.buffer.push(o),
            SharedEvent::InitDone => {
                let new: Store = p.buffer.drain(..).map(|o| (packed_key(&o), o)).collect();
                for k in st.keys().filter(|k| !new.contains_key(*k)) {
                    p.upserts.remove(k);
                    p.deletes.insert(k.clone());
                }
                for k in new.keys() {
                    p.deletes.remove(k);
                    p.upserts.insert(k.clone());
                }
                *st = new;
            }
            SharedEvent::Apply(o) => {
                let k = packed_key(&o);
                p.deletes.remove(&k);
                p.upserts.insert(k.clone());
                st.insert(k, o);
            }
            SharedEvent::Delete(o) => {
                if let Some(k) = identity(&o)
                    && st.remove(&k).is_some()
                {
                    p.upserts.remove(&k);
                    p.deletes.insert(k);
                }
            }
        }
    }

    /// Take over new warning marks: the rows whose mark flips are due again.
    fn mark(&mut self, marked: Marked) {
        let Some(column) = &mut self.renderer.events else {
            return;
        };
        let st = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let flipped = column.marked.symmetric_difference(&marked);
        let flipped = flipped.filter(|k| st.contains_key(*k)).cloned();
        self.pending.upserts.extend(flipped);
        column.marked = marked;
    }

    /// Move what changed into `upserts` and `deletes`.
    fn flush(&mut self, upserts: &mut Vec<Arc<Row>>, deletes: &mut Vec<ObjectKey>) {
        let p = &mut self.pending;
        let usage = std::mem::take(&mut p.usage);
        // Only take `Arc`s under the lock: rendering must not block the
        // controller's reads of the store.
        let objs: Vec<(Arc<PackedObject>, bool)> = {
            let st = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = p.upserts.iter().filter_map(|k| st.get(k));
            let mut objs: Vec<(Arc<PackedObject>, bool)> =
                changed.map(|o| (o.clone(), true)).collect();
            if usage {
                let rest = st.iter().filter(|(k, _)| !p.upserts.contains(*k));
                for (at, o) in rest {
                    let kept = p.sent.get_mut(at);
                    let Some((row, base)) = kept.and_then(|(r, b)| Some((r, b.as_ref()?))) else {
                        objs.push((o.clone(), false));
                        continue;
                    };
                    if let Some(new) = self.renderer.patched(at, row, base)
                        && new != *row
                    {
                        row.clone_from(&new);
                        upserts.push(Arc::new(new));
                    }
                }
            }
            objs
        };
        for (o, changed) in objs {
            let obj = o.value();
            let Some(row) = self.renderer.row(&obj) else {
                continue;
            };
            if self.polled {
                let at = (row.key.namespace.clone(), row.key.name.clone());
                if !changed && p.sent.get(&at).is_some_and(|(r, _)| *r == row) {
                    continue;
                }
                let desc = self.renderer.desc.as_deref();
                let base = desc.and_then(|d| d.metrics_base(&obj));
                p.sent.insert(at, (row.clone(), base));
            }
            upserts.push(Arc::new(row));
        }
        p.upserts.clear();
        for k in p.deletes.drain() {
            p.sent.remove(&k);
            deletes.push(self.renderer.key(&k));
        }
    }

    fn dirty(&self) -> bool {
        let p = &self.pending;
        p.usage || !p.upserts.is_empty() || !p.deletes.is_empty()
    }
}

/// Keep the mixed table `view` up to date until the watches close. Only rows
/// that changed are sent.
pub async fn run_mixed(view: Gvr, sources: Vec<Source>, tx: UnboundedSender<Action>) {
    let usage = usage_columns(
        sources
            .iter()
            .filter(|s| !s.metrics.is_empty())
            .filter_map(|s| s.desc.as_deref()),
    );
    let mut cols = columns(&usage);
    let events = sources
        .iter()
        .any(|s| s.warnings.is_some())
        .then(|| EventColumn::add(&mut cols));
    let _ = tx.send(Action::SetColumns(view.clone(), cols));
    let mut marks = stream::SelectAll::new();
    let mut kinds = Vec::new();
    let mut streams = Vec::new();
    let mut polls = stream::SelectAll::new();
    for (i, s) in sources.into_iter().enumerate() {
        let polled = !s.metrics.is_empty();
        kinds.push(Kind {
            renderer: Renderer {
                row_gvr: Arc::new(row_gvr(&view, &s.gvr)),
                gvr: s.gvr,
                kind: s.kind,
                desc: s.desc,
                usage: !usage.is_empty(),
                events: events.clone(),
                metrics: None,
            },
            store: s.store,
            conn: ConnState::default(),
            polled,
            pending: Pending::default(),
        });
        if polled {
            let resource = kinds[i].renderer.gvr.resource.clone();
            polls.push(
                stream::unfold((s.metrics, resource), |(mut m, r)| async move {
                    let set = metrics_changed(&mut m).await;
                    Some(((set, metrics_denied(&m, &r)), (m, r)))
                })
                .map(move |set| (i, set))
                .boxed(),
            );
        }
        if s.warnings.is_some() {
            marks.push(
                stream::unfold(s.warnings, |mut w| async move {
                    let marked = event_marks::changed(&mut w).await;
                    Some((marked, w))
                })
                .map(move |marked| (i, marked))
                .boxed(),
            );
        }
        streams.push(
            stream::unfold(
                s.watch,
                |mut w| async move { w.recv().await.map(|e| (e, w)) },
            )
            .map(move |e| (i, e))
            .boxed(),
        );
    }
    let mut all = stream::select_all(streams);
    // The first flush resets the table, so that an empty one is shown as such.
    let (mut shown, mut synced) = (false, false);
    let mut told_denied = false;
    if kinds.is_empty() {
        // Nothing may be listed: an empty table rather than none.
        let _ = tx.send(Action::TableDelta(view.clone(), Delta::reset(Vec::new())));
        return;
    }
    let mut tick = tokio::time::interval(FLUSH);
    loop {
        tokio::select! {
            ev = all.next() => {
                let Some((i, ev)) = ev else { break };
                if let SharedEvent::Status(c) = &ev {
                    kinds[i].conn = c.clone();
                    let worst = combined(kinds.iter().map(|k| &k.conn));
                    let _ = tx.send(Action::ViewConn(view.clone(), worst));
                }
                synced |= matches!(ev, SharedEvent::InitDone);
                kinds[i].apply(ev);
            }
            Some((i, marked)) = marks.next() => kinds[i].mark(marked),
            Some((i, (set, denied))) = polls.next() => {
                if let Some(why) = denied
                    && !std::mem::replace(&mut told_denied, true)
                {
                    let _ = tx.send(Action::Error(why));
                }
                kinds[i].renderer.metrics = set;
                kinds[i].pending.usage = true;
            }
            _ = tick.tick(), if kinds.iter().any(Kind::dirty) || (synced && !shown) => {
                let (mut upserts, mut deletes) = (Vec::new(), Vec::new());
                for kind in &mut kinds {
                    kind.flush(&mut upserts, &mut deletes);
                }
                let send = |d| {
                    let _ = tx.send(Action::TableDelta(view.clone(), d));
                };
                if !shown {
                    shown = true;
                    send(Delta::Reset(upserts));
                    continue;
                }
                if !upserts.is_empty() {
                    send(Delta::Upsert(upserts));
                }
                if !deletes.is_empty() {
                    send(Delta::Delete(deletes));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(name: &str) -> Value {
        json!({"metadata": {"name": name, "namespace": "n"}})
    }

    fn obj(name: &str) -> Arc<PackedObject> {
        Arc::new(PackedObject::new(&value(name)).expect("named"))
    }

    #[test]
    fn a_relist_of_one_source_leaves_the_others() {
        use SharedEvent::{Apply, Delete, Init, InitApply, InitDone};
        let mut m = Merge::default();
        for e in [Init, InitApply(obj("a"))] {
            let pushed = m.push(0, e);
            assert!(pushed.is_empty(), "{pushed:?}");
        }
        assert_eq!(m.push(0, InitDone), [Init, InitApply(obj("a")), InitDone]);
        m.push(1, Init);
        m.push(1, InitApply(obj("b")));
        assert_eq!(m.push(1, InitDone), [Apply(obj("b"))]);
        m.push(0, Init);
        let out = m.push(0, InitDone);
        assert!(matches!(&out[..], [Delete(o)] if o["metadata"]["name"] == "a"));
    }

    #[test]
    fn mixed_rows_of_equal_names_stay_apart() {
        let view = Gvr::new("k9rs.view", "7", "mixed");
        let row = |gvr: &Gvr, kind: &str| {
            let r = Renderer {
                row_gvr: Arc::new(row_gvr(&view, gvr)),
                gvr: gvr.clone(),
                kind: kind.into(),
                desc: None,
                usage: false,
                events: None,
                metrics: None,
            };
            r.row(&value("web")).expect("row")
        };
        let dep = row(&Gvr::deployments(), "Deployment");
        let pod = row(&Gvr::pods(), "Pod");
        assert_ne!(dep.key, pod.key);
        assert_eq!(row_ref(Some(&view), &dep.key), "apps/v1/deployments|n/web");
        let plain = ObjectKey::new(view.clone(), Some("n".into()), "web");
        assert_eq!(row_ref(Some(&view), &plain), "n/web");
    }

    #[test]
    fn a_poll_patches_a_row_as_a_full_render_would() {
        let pods = k9rs_resources::Registry::builtin()
            .get(&Gvr::pods())
            .cloned()
            .map(Arc::new);
        let obj = json!({"metadata": {"name": "a", "namespace": "n"},
            "spec": {"containers": [{"name": "c"}]}});
        let mut r = Renderer {
            row_gvr: Arc::new(Gvr::pods()),
            gvr: Gvr::pods(),
            kind: "Pod".into(),
            desc: pods,
            usage: true,
            events: None,
            metrics: None,
        };
        let before = r.row(&obj).expect("row");
        let base = r.desc.as_ref().and_then(|d| d.metrics_base(&obj));
        let mut set = MetricsSet::new();
        let (key, c) = k9rs_resources::pod_usage(Some("n".into()), "a", [("c", "7m", "1Mi")]);
        set.insert_pod_containers(key, c);
        r.metrics = Some(set);
        let at = (Some("n".to_owned()), "a".to_owned());
        let patched = r.patched(&at, &before, &base.expect("kept"));
        assert_ne!(patched.as_ref(), Some(&before));
        assert_eq!(patched, r.row(&obj));
    }

    /// The next table change.
    async fn delta(rx: &mut UnboundedReceiver<Action>) -> Delta {
        loop {
            if let Action::TableDelta(_, d) = rx.recv().await.expect("running") {
                return d;
            }
        }
    }

    #[tokio::test]
    async fn only_changed_rows_are_sent_after_the_first_screen() {
        use SharedEvent::{Apply, Delete, Init, InitApply, InitDone};
        let view = Gvr::new("k9rs.view", "7", "mixed");
        let (mut senders, mut sources) = (Vec::new(), Vec::new());
        for gvr in [Gvr::deployments(), Gvr::pods()] {
            let (tx, rx) = unbounded_channel();
            senders.push(tx);
            sources.push(Source {
                kind: gvr.resource.clone(),
                gvr,
                desc: None,
                watch: Watch::Merged(rx, TaskGuard(tokio::spawn(async {}))),
                store: Arc::default(),
                metrics: Vec::new(),
                warnings: None,
            });
        }
        let (tx, mut rx) = unbounded_channel();
        let task = tokio::spawn(run_mixed(view, sources, tx));
        for tx in &senders {
            for e in [Init, InitApply(obj("a")), InitApply(obj("b")), InitDone] {
                tx.send(e).expect("sent");
            }
        }
        assert!(matches!(delta(&mut rx).await, Delta::Reset(rows) if rows.len() == 4));

        senders[1].send(Apply(obj("c"))).expect("sent");
        assert!(
            matches!(delta(&mut rx).await, Delta::Upsert(rows) if rows.len() == 1 && rows[0].key.name == "c")
        );

        senders[0].send(Delete(value("a"))).expect("sent");
        assert!(
            matches!(delta(&mut rx).await, Delta::Delete(keys) if keys.len() == 1 && keys[0].name == "a")
        );

        // A relist of one kind upserts what it lists and deletes what is gone.
        for e in [Init, InitApply(obj("a")), InitDone] {
            senders[1].send(e).expect("sent");
        }
        assert!(matches!(delta(&mut rx).await, Delta::Upsert(rows) if rows.len() == 1));
        assert!(matches!(delta(&mut rx).await, Delta::Delete(keys) if keys.len() == 2));
        task.abort();
    }

    #[test]
    fn secrets_and_config_maps_are_watched_by_metadata_alone() {
        let reg = k9rs_resources::Registry::builtin();
        let needs = |gvr: Gvr| needs_objects(reg.get(&gvr));
        assert!(!needs(Gvr::core("v1", "secrets")));
        assert!(!needs(Gvr::core("v1", "configmaps")));
        assert!(needs(Gvr::pods()));
        assert!(needs(Gvr::deployments()));
        assert!(needs(Gvr::nodes()));
    }
}
