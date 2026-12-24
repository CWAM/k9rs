//! Views over more than one watch: several namespaces merged into one stream,
//! and mixed-kind tables with a `KIND` column.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use futures::stream::{self, BoxStream, SelectAll, StreamExt};
use k9rs_core::{
    Action, CellValue, ColumnKind, ColumnSpec, Delta, Gvr, Health, ObjectKey, Row, Scope, Timestamp,
};
use k9rs_kube::{SharedEvent, SharedSubscription};
use k9rs_resources::{Descriptor, RenderCtx};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::command::NsArg;
use crate::live::{FLUSH, Store, StoreKey, TaskGuard};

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

fn key_of(o: &Value) -> Option<StoreKey> {
    let name = o.pointer("/metadata/name")?.as_str()?.to_owned();
    let ns = o
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((ns, name))
}

/// Turns the events of several sources into those of one. A source that relists
/// becomes `Apply`s plus `Delete`s of what vanished, so it never resets the
/// others, and one that never syncs (forbidden namespace) does not block them.
#[derive(Default)]
struct Merge {
    buffers: HashMap<usize, Vec<Arc<Value>>>,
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
                let new: HashSet<StoreKey> = objs.iter().filter_map(|o| key_of(o)).collect();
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
                if let Some(k) = key_of(&o) {
                    self.known.entry(source).or_default().insert(k);
                }
                vec![SharedEvent::Apply(o)]
            }
            SharedEvent::Delete(o) => {
                if let Some(k) = key_of(&o) {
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

/// The columns of a mixed table.
const COLUMNS: [&str; 6] = ["NAMESPACE", "NAME", "KIND", "READY", "STATUS", "AGE"];

/// The key gvr of a row of kind `real` in the view `view`: it keeps a
/// deployment and a service of the same name apart.
fn row_gvr(view: &Gvr, real: &Gvr) -> Gvr {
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
}

/// The column specs of a mixed table.
fn columns() -> Vec<ColumnSpec> {
    COLUMNS
        .iter()
        .map(|name| {
            let mut c = ColumnSpec::text(*name);
            if *name == "AGE" {
                c.kind = ColumnKind::Timestamp;
            }
            c
        })
        .collect()
}

/// Project the descriptor row of `obj` onto the common columns.
fn mixed_row(
    view: &Gvr,
    src_gvr: &Gvr,
    kind: &str,
    desc: Option<&Descriptor>,
    obj: &Value,
) -> Option<Row> {
    let (ns, name) = key_of(obj)?;
    let rc = RenderCtx {
        all_namespaces: true,
        metrics: None,
    };
    let rendered = desc.and_then(|d| Some((d.column_specs(true), d.render(obj, &rc)?)));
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
    let cells = vec![
        ns.clone().map_or(CellValue::Missing, CellValue::Text),
        CellValue::Text(name.clone()),
        CellValue::Text(kind.to_owned()),
        cell("READY")
            .or_else(|| cell("COMPLETIONS"))
            .unwrap_or(CellValue::Missing),
        cell("STATUS").unwrap_or(CellValue::Missing),
        age,
    ];
    let (health, labels) = rendered.map_or_else(
        || (Health::Unknown, std::collections::BTreeMap::new()),
        |(_, r)| (r.health, r.labels),
    );
    Some(Row {
        key: ObjectKey::new(row_gvr(view, src_gvr), ns, name),
        cells,
        health,
        labels,
    })
}

/// Keep the mixed table `view` up to date until the watches close.
pub async fn run_mixed(view: Gvr, sources: Vec<Source>, tx: UnboundedSender<Action>) {
    let _ = tx.send(Action::SetColumns(view.clone(), columns()));
    let mut meta = Vec::new();
    let mut streams = Vec::new();
    for (i, s) in sources.into_iter().enumerate() {
        meta.push((s.gvr, s.kind, s.desc, s.store));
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
    let mut buffers: Vec<Vec<Arc<Value>>> = vec![Vec::new(); meta.len()];
    let mut dirty = false;
    let mut tick = tokio::time::interval(FLUSH);
    loop {
        tokio::select! {
            ev = all.next() => {
                let Some((i, ev)) = ev else { break };
                let store = &meta[i].3;
                let lock = || store.lock().unwrap_or_else(PoisonError::into_inner);
                match ev {
                    SharedEvent::Status(c) => { let _ = tx.send(Action::ConnState(c)); }
                    SharedEvent::Init => buffers[i].clear(),
                    SharedEvent::InitApply(o) => buffers[i].push(o),
                    SharedEvent::InitDone => {
                        let mut st = lock();
                        st.clear();
                        st.extend(buffers[i].drain(..).filter_map(|o| Some((key_of(&o)?, o))));
                        dirty = true;
                    }
                    SharedEvent::Apply(o) => if let Some(k) = key_of(&o) {
                        lock().insert(k, o);
                        dirty = true;
                    },
                    SharedEvent::Delete(o) => if let Some(k) = key_of(&o) {
                        dirty |= lock().remove(&k).is_some();
                    },
                }
            }
            _ = tick.tick(), if dirty => {
                // TODO(phase-3): upsert changed rows only, as single-kind views do.
                let mut rows = Vec::new();
                for (gvr, kind, desc, store) in &meta {
                    let st = store.lock().unwrap_or_else(PoisonError::into_inner);
                    rows.extend(st.values().filter_map(|o| {
                        mixed_row(&view, gvr, kind, desc.as_deref(), o)
                    }));
                }
                let _ = tx.send(Action::TableDelta(view.clone(), Delta::reset(rows)));
                dirty = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(name: &str) -> Arc<Value> {
        Arc::new(json!({"metadata": {"name": name, "namespace": "n"}}))
    }

    #[test]
    fn a_relist_of_one_source_leaves_the_others() {
        use SharedEvent::{Apply, Delete, Init, InitApply, InitDone};
        let mut m = Merge::default();
        for e in [Init, InitApply(obj("a"))] {
            assert!(m.push(0, e).is_empty());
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
        let row = |gvr: &Gvr, kind| mixed_row(&view, gvr, kind, None, &obj("web")).expect("row");
        let dep = row(&Gvr::deployments(), "Deployment");
        let pod = row(&Gvr::pods(), "Pod");
        assert_ne!(dep.key, pod.key);
        assert_eq!(row_ref(Some(&view), &dep.key), "apps/v1/deployments|n/web");
        let plain = ObjectKey::new(view.clone(), Some("n".into()), "web");
        assert_eq!(row_ref(Some(&view), &plain), "n/web");
    }
}
