//! `:xray`: an owner / relationship tree kept live from reflector watches.

use crate::multi::{Namespaces, Watch};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::stream::{self, BoxStream, StreamExt};
use k9rs_core::{Action, Gvr, ObjectKey, Scope};
use k9rs_kube::{Discovery, ReflectorManager, SharedEvent};
use k9rs_resources::tree::{OwnerGraph, TreeNode};
use k9rs_tui::input::MouseInput;
use k9rs_tui::{Component, KeyHint, TreeView};
use ratatui::Frame;
use ratatui::layout::Rect;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

/// Rebuilds are spaced at least this far apart.
const DEBOUNCE: Duration = Duration::from_millis(500);

/// `(resource, metadata is enough)` of every kind a tree is made of.
const KINDS: &[(&str, bool)] = &[
    ("deployments", false),
    ("replicasets", false),
    ("statefulsets", false),
    ("daemonsets", false),
    ("jobs", false),
    ("cronjobs", false),
    ("pods", false),
    ("services", false),
    ("ingresses", false),
    ("persistentvolumeclaims", false),
    ("persistentvolumes", false),
    ("configmaps", true),
    ("secrets", true),
    ("serviceaccounts", true),
];

/// A [`TreeView`] the watch task can update while the UI shows it.
#[derive(Clone)]
pub struct SharedTree(Arc<Mutex<TreeView>>);

impl SharedTree {
    /// Wrap a view.
    pub fn new(view: TreeView) -> Self {
        Self(Arc::new(Mutex::new(view)))
    }

    fn lock(&self) -> MutexGuard<'_, TreeView> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The object under the cursor.
    pub fn selected(&self) -> Option<ObjectKey> {
        self.lock().selected()
    }
}

impl std::fmt::Debug for SharedTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedTree")
    }
}

impl Component for SharedTree {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.lock().handle_action(action)
    }
    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.lock().draw(frame, area);
    }
    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        self.lock().handle_mouse(event)
    }
    fn title(&self) -> String {
        "xray".to_owned()
    }
    fn hints(&self) -> Vec<KeyHint> {
        self.lock().hints()
    }
}

struct Source {
    gvr: Gvr,
    kind: String,
    objects: HashMap<(Option<String>, String), Value>,
    synced: bool,
}

/// The watches of one tree.
pub struct Xray {
    sources: Vec<Source>,
    events: BoxStream<'static, (usize, SharedEvent)>,
    root: Gvr,
    only: Option<(Option<String>, String)>,
}

fn events(i: usize, sub: Watch) -> BoxStream<'static, (usize, SharedEvent)> {
    stream::unfold(sub, move |mut sub| async move {
        let ev = sub.recv().await?;
        Some(((i, ev), sub))
    })
    .boxed()
}

impl Xray {
    /// The kinds a tree of `root` objects is made of, with whether their
    /// metadata is enough.
    pub fn kinds(discovery: &Discovery, root: &Gvr) -> Vec<(Gvr, bool)> {
        let mut wanted: Vec<(Gvr, bool)> = KINDS
            .iter()
            .filter_map(|&(r, meta)| Some((discovery.resolve(r)?, meta)))
            .collect();
        // A root of a kind not listed above is watched whole, for its status.
        if !wanted
            .iter()
            .any(|(g, _)| g.group == root.group && g.resource == root.resource)
        {
            wanted.push((root.clone(), false));
        }
        wanted
    }

    /// Subscribe to [`Self::kinds`], each in the namespaces `listed` gives for
    /// it (`None`: not watched). `root` objects head the trees; `only`
    /// restricts them to one object (`namespace`, `name`).
    pub fn subscribe(
        reflectors: &ReflectorManager,
        discovery: &Discovery,
        root: Gvr,
        listed: impl Fn(&Gvr) -> Option<Namespaces>,
        only: Option<(Option<String>, String)>,
    ) -> Self {
        let mut sources = Vec::new();
        let mut streams = Vec::new();
        for (gvr, meta) in Self::kinds(discovery, &root) {
            let Some(namespaces) = listed(&gvr) else {
                continue;
            };
            let info = discovery.get(&gvr);
            let namespaces = if info.is_some_and(|i| !i.namespaced) {
                Scope::Cluster.into()
            } else {
                namespaces
            };
            let subs = namespaces
                .scopes()
                .iter()
                .map(|s| {
                    if meta {
                        reflectors.subscribe_metadata(&gvr, s)
                    } else {
                        reflectors.subscribe(&gvr, s)
                    }
                })
                .collect();
            streams.push(events(sources.len(), Watch::new(subs)));
            sources.push(Source {
                kind: info.map(|i| i.kind.clone()).unwrap_or_default(),
                gvr,
                objects: HashMap::new(),
                synced: false,
            });
        }
        Self {
            sources,
            events: stream::select_all(streams).boxed(),
            root,
            only,
        }
    }

    fn apply(&mut self, i: usize, ev: SharedEvent) -> bool {
        let Some(src) = self.sources.get_mut(i) else {
            return false;
        };
        let key = |o: &Value| {
            let name = o.pointer("/metadata/name")?.as_str()?.to_owned();
            let ns = o.pointer("/metadata/namespace").and_then(Value::as_str);
            Some((ns.map(str::to_owned), name))
        };
        match ev {
            SharedEvent::Status(_) => return false,
            SharedEvent::Init => src.objects.clear(),
            SharedEvent::InitDone => src.synced = true,
            SharedEvent::InitApply(o) | SharedEvent::Apply(o) => {
                // The graph edits `kind`, so it keeps its own copy.
                let mut o = Arc::unwrap_or_clone(o);
                let Some(k) = key(&o) else { return false };
                // Watched objects may lack `kind` (or say
                // `PartialObjectMetadata`); the graph matches owners by it.
                if let Some(m) = o.as_object_mut() {
                    m.insert("kind".into(), src.kind.clone().into());
                }
                src.objects.insert(k, o);
            }
            SharedEvent::Delete(o) => {
                let Some(k) = key(&o) else { return false };
                src.objects.remove(&k);
            }
        }
        true
    }

    fn roots(&self) -> Vec<TreeNode> {
        let graph = OwnerGraph::build(
            self.sources
                .iter()
                .flat_map(|s| s.objects.values().map(move |o| (s.gvr.clone(), o))),
        );
        graph
            .roots_for(&self.root)
            .iter()
            .filter_map(|id| graph.tree_from(id))
            .filter(|n| match &self.only {
                Some((ns, name)) => n.key.namespace == *ns && n.name == *name,
                None => true,
            })
            .collect()
    }

    /// Keep `tree` up to date until the task is aborted.
    pub async fn run(mut self, tree: SharedTree, tx: UnboundedSender<Action>) {
        let (mut dirty, mut built) = (false, false);
        let mut tick = tokio::time::interval(DEBOUNCE);
        tick.tick().await;
        loop {
            let due = tokio::select! {
                ev = self.events.next() => {
                    let Some((i, ev)) = ev else { break };
                    dirty |= self.apply(i, ev);
                    // Show the first tree as soon as every watch has listed.
                    !built && self.sources.iter().all(|s| s.synced)
                }
                // Also covers kinds that never sync (RBAC).
                _ = tick.tick() => dirty,
            };
            if due {
                let roots = self.roots();
                tree.lock().set_roots(roots);
                let _ = tx.send(Action::Render);
                (dirty, built) = (false, true);
            }
        }
    }
}
