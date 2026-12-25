//! `:xray`: an owner / relationship tree kept live from reflector watches.

use crate::actions::{generic_descriptor, resolve_actions};
use crate::multi::{Namespaces, Watch};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::stream::{self, BoxStream, SelectAll, StreamExt};
use k9rs_core::{Action, Gvr, ObjectKey, Scope};
use k9rs_kube::{AccessCache, Discovery, ReflectorManager, SharedEvent};
use k9rs_resources::tree::{OwnerGraph, TreeNode};
use k9rs_resources::{ActionState, DisabledReason, Registry};
use k9rs_tui::input::MouseInput;
use k9rs_tui::{Component, KeyHint, Refused, Selection, TreeView};
use ratatui::Frame;
use ratatui::layout::Rect;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

/// Most custom resource kinds one tree adds to the built-in ones.
const MAX_EXTRA_KINDS: usize = 12;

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
    fn selection(&self) -> Option<Selection> {
        let tree = self.lock();
        Some(Selection {
            key: tree.selected(),
            marked: tree.marked(),
            ..Selection::default()
        })
    }
    fn title(&self) -> String {
        "xray".to_owned()
    }
    fn hints(&self) -> Vec<KeyHint> {
        self.lock().hints()
    }
}

/// Is `group` one that custom resources live in?
fn is_custom_group(group: &str) -> bool {
    group.contains('.') && !group.ends_with(".k8s.io")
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
    events: SelectAll<BoxStream<'static, (usize, SharedEvent)>>,
    /// To watch the kinds that owners turn out to have.
    reflectors: ReflectorManager,
    discovery: Arc<Discovery>,
    namespaces: Namespaces,
    /// Kinds added after the start, at most [`MAX_EXTRA_KINDS`].
    extra: usize,
    root: Gvr,
    only: Option<(Option<String>, String)>,
    /// To grey the footer keys RBAC refuses.
    gate: Option<Gate>,
}

/// What it takes to ask which actions RBAC refuses on a node.
pub struct Gate {
    /// The session's access answers.
    pub access: Arc<AccessCache>,
    /// The column descriptors, which say what a kind can do.
    pub registry: Registry,
}

fn events(i: usize, sub: Watch) -> BoxStream<'static, (usize, SharedEvent)> {
    stream::unfold(sub, move |mut sub| async move {
        let ev = sub.recv().await?;
        Some(((i, ev), sub))
    })
    .boxed()
}

/// Ask `gate` about the kinds and namespaces of `roots` not asked about yet.
/// `true` when there were any.
async fn ask(
    gate: &Gate,
    discovery: &Discovery,
    roots: &[TreeNode],
    refused: &mut Refused,
) -> bool {
    let mut wanted: HashSet<(Gvr, Option<String>)> = HashSet::new();
    let mut nodes: Vec<&TreeNode> = roots.iter().collect();
    while let Some(n) = nodes.pop() {
        let at = ((*n.key.gvr).clone(), n.key.namespace.clone());
        if !refused.contains_key(&at) {
            wanted.insert(at);
        }
        nodes.extend(&n.children);
    }
    let asked = !wanted.is_empty();
    let answers = wanted.into_iter().map(|(gvr, ns)| async move {
        let namespaced = discovery.get(&gvr).is_none_or(|i| i.namespaced);
        let desc = gate.registry.get(&gvr).cloned();
        let desc = desc.unwrap_or_else(|| generic_descriptor(&gvr, namespaced));
        let actions = resolve_actions(&desc, ns.as_deref(), false, &gate.access).await;
        let denied = actions
            .into_iter()
            .filter(|(_, s)| matches!(s, ActionState::Disabled(DisabledReason::Forbidden { .. })))
            .map(|(a, _)| a.id)
            .collect();
        ((gvr, ns), denied)
    });
    refused.extend(futures::future::join_all(answers).await);
    asked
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
    /// restricts them to one object (`namespace`, `name`). Custom resources
    /// are added: those of a custom root's API group, and the kinds that
    /// `ownerReferences` name, looked for in `namespaces`.
    pub fn subscribe(
        reflectors: &ReflectorManager,
        discovery: &Arc<Discovery>,
        root: Gvr,
        namespaces: Namespaces,
        listed: impl Fn(&Gvr) -> Option<Namespaces>,
        only: Option<(Option<String>, String)>,
    ) -> Self {
        let mut xray = Self {
            sources: Vec::new(),
            events: SelectAll::new(),
            reflectors: reflectors.clone(),
            discovery: discovery.clone(),
            namespaces,
            extra: 0,
            root,
            only,
            gate: None,
        };
        for (gvr, meta) in Self::kinds(discovery, &xray.root) {
            if let Some(namespaces) = listed(&gvr) {
                xray.watch(gvr, &namespaces, meta);
            }
        }
        // Operators' children are mostly kinds of their own group.
        if is_custom_group(&xray.root.group) {
            let mut siblings: Vec<Gvr> = discovery
                .iter()
                .map(|(g, _)| g)
                .filter(|g| g.group == xray.root.group && !g.resource.contains('/'))
                .cloned()
                .collect();
            siblings.sort();
            for gvr in siblings {
                xray.add_kind(gvr);
            }
        }
        xray
    }

    fn watch(&mut self, gvr: Gvr, namespaces: &Namespaces, metadata: bool) {
        let info = self.discovery.get(&gvr);
        let namespaces = if info.is_some_and(|i| !i.namespaced) {
            Scope::Cluster.into()
        } else {
            namespaces.clone()
        };
        let subs = namespaces
            .scopes()
            .iter()
            .map(|s| {
                if metadata {
                    self.reflectors.subscribe_metadata(&gvr, s)
                } else {
                    self.reflectors.subscribe(&gvr, s)
                }
            })
            .collect();
        self.events
            .push(events(self.sources.len(), Watch::new(subs)));
        self.sources.push(Source {
            kind: info.map(|i| i.kind.clone()).unwrap_or_default(),
            gvr,
            objects: HashMap::new(),
            synced: false,
        });
    }

    /// Watch one more kind, unless it already is or enough have been added. A
    /// kind RBAC refuses simply stays empty.
    fn add_kind(&mut self, gvr: Gvr) {
        let known = self
            .sources
            .iter()
            .any(|s| s.gvr.group == gvr.group && s.gvr.resource == gvr.resource);
        if known || self.extra >= MAX_EXTRA_KINDS {
            return;
        }
        self.extra += 1;
        let namespaces = self.namespaces.clone();
        self.watch(gvr, &namespaces, false);
    }

    /// Spend what is left of [`MAX_EXTRA_KINDS`] on the other custom kinds:
    /// an object that owns nothing shows only if its kind is watched. Run once
    /// the tree's objects have named their owners, which come first.
    fn add_other_kinds(&mut self) {
        let root_namespaced = self.discovery.get(&self.root).is_none_or(|i| i.namespaced);
        let mut others: Vec<Gvr> = self
            .discovery
            .iter()
            // A namespaced object cannot own a cluster-wide one.
            .filter(|(g, i)| {
                is_custom_group(&g.group) && i.preferred && (i.namespaced || !root_namespaced)
            })
            .map(|(g, _)| g.clone())
            .collect();
        others.sort();
        for gvr in others {
            self.add_kind(gvr);
        }
    }

    /// Watch the custom kinds that own `obj`: they stand between a root and
    /// the objects already watched.
    fn add_owners(&mut self, obj: &Value) {
        let owners = obj
            .pointer("/metadata/ownerReferences")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        let wanted: Vec<Gvr> = owners
            .filter_map(|o| {
                let version = o.get("apiVersion")?.as_str()?;
                let group = version.split_once('/').map_or("", |(g, _)| g);
                let kind = o.get("kind")?.as_str()?;
                is_custom_group(group).then_some(())?;
                self.discovery
                    .iter()
                    .find(|(g, i)| g.group == group && i.kind == kind)
                    .map(|(g, _)| g.clone())
            })
            .collect();
        for gvr in wanted {
            self.add_kind(gvr);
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
                let mut o = o.value();
                self.add_owners(&o);
                let Some(src) = self.sources.get_mut(i) else {
                    return false;
                };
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

    /// Grey the footer keys `gate` refuses on the node under the cursor.
    #[must_use]
    pub fn with_gate(mut self, gate: Gate) -> Self {
        self.gate = Some(gate);
        self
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
        let mut refused = Refused::new();
        let (mut filled, mut ticks) = (false, 0);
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
                _ = tick.tick() => {
                    ticks += 1;
                    dirty
                }
            };
            // A kind RBAC refuses never syncs: do not wait for it for ever.
            if !filled && (ticks >= 2 || self.sources.iter().all(|s| s.synced)) {
                filled = true;
                self.add_other_kinds();
            }
            if due {
                let roots = self.roots();
                tree.lock().set_roots(roots.clone());
                let _ = tx.send(Action::Render);
                if let Some(gate) = &self.gate
                    && ask(gate, &self.discovery, &roots, &mut refused).await
                {
                    tree.lock().set_refused(refused.clone());
                    let _ = tx.send(Action::Render);
                }
                (dirty, built) = (false, true);
            }
        }
    }
}
