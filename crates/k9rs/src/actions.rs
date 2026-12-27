//! Mutating actions in the app: key → action table → dialogs → `k9rs_kube::ops`.
//!
//! The UI root forwards every key the table does not bind as
//! [`CtlMsg::Key`](crate::msg::CtlMsg::Key) together with the table's selection.
//! The controller turns that into a [`ViewCtx`] and calls
//! [`ActionService::on_key`], which runs the whole flow on a background task:
//!
//! 1. resolve what is available for the view with
//!    [`k9rs_resources::actions::available_actions`] (RBAC answers come from the
//!    cached `AccessCache`; read-only mode is applied *there*, nowhere else);
//! 2. find the action or plugin bound to the key; disabled actions explain why
//!    in the flash line, mutating keys in read-only mode say so;
//! 3. ask the user through modal dialogs ([`Io::ask`] sends a
//!    [`UiCmd::Dialog`] and awaits the answer the root sends back as
//!    [`CtlMsg::Dialog`](crate::msg::CtlMsg::Dialog));
//! 4. call the matching `ops` function and report [`OpOutcome`]/[`OpError`](k9rs_kube::OpError) in the
//!    flash line.
//!
//! Flows are plain `async fn`s over [`Io`], so tests drive them with a fake API
//! server and answer dialogs programmatically.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use k9rs_core::json::str_at;
use k9rs_core::{Action, Gvr, Key, ObjectKey};
use k9rs_kube::ops::{self, DeleteOpts, DrainEvent, DrainOpts, OpOutcome, OpResult, Propagation};
use k9rs_kube::{AccessCache, Discovery};
use k9rs_plugin::{ClusterInfo, PluginSet, ScopeCtx};
use k9rs_resources::actions::{ACTIONS, ActionDef, ActionState, DisabledReason, available_actions};
use k9rs_resources::descriptor::Capability;
use k9rs_resources::high_blast_radius;
use k9rs_resources::{DataSource, Descriptor};
use k9rs_tui::keymap::{Preset, ids, normalize};

use crate::keys::{Keys, Press};
use k9rs_tui::{
    ConfirmDialog, Dialog, DialogValue, FieldKind, FieldSpec, InputDialog, KeyHint, KeySpec,
    Keymap, ProgressDialog, ProgressLines, Selection, TypeNameDialog,
};
use kube::Client;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::cluster;
use crate::drafts::Drafts;
use crate::live::Store;
use crate::msg::UiCmd;
use crate::plugin_exec::{self, Runner, SystemRunner};

// ------------------------------------------------------------------- keymap

/// The key bindings of table views: the k9s preset minus the bindings that
/// would shadow action keys (`ctrl-d` is *delete* in k9s, not half-page-down;
/// `l` is *logs*, not "right").
pub fn table_keymap() -> Keymap {
    table_keymap_for(Preset::K9s)
}

/// [`table_keymap`] for a `k9rs.keymap` preset.
pub fn table_keymap_for(preset: Preset) -> Keymap {
    let mut over: HashMap<String, Vec<KeySpec>> = HashMap::new();
    over.insert(ids::HALF_DOWN.to_owned(), Vec::new());
    // `w` warps to the row's namespace; wide columns are `ctrl-w`, as in k9s.
    for (id, key) in [
        (ids::RIGHT, "right"),
        (ids::LEFT, "left"),
        (ids::TOGGLE_WIDE, "ctrl-w"),
    ] {
        if let Ok(spec) = key.parse() {
            over.insert(id.to_owned(), vec![spec]);
        }
    }
    Keymap::preset(preset).with_overrides(&over).0
}

pub(crate) fn single_key(spec: &str) -> Option<Key> {
    let spec: KeySpec = spec.parse().ok()?;
    match spec.keys() {
        [k] => Some(normalize(*k)),
        _ => None,
    }
}

// --------------------------------------------------------------- suspending

/// Runs blocking work that needs the real terminal (editor, shell, plugin).
pub trait Suspend: Send + Sync {
    /// Run `job` with the TUI suspended; completes when it has run.
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()>;
}

/// Suspends through the event loop ([`k9rs_tui::app::Suspender`]).
pub struct TuiSuspend(pub k9rs_tui::app::Suspender);

impl Suspend for TuiSuspend {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()> {
        let s = self.0.clone();
        // Ctrl-C now reaches k9rs as a signal too; it is meant for the child.
        let guard = crate::signals::hold_interrupt();
        Box::pin(async move {
            let _ = s.run(job).await;
            drop(guard);
        })
    }
}

/// Runs the job right away without touching a terminal (tests, headless).
pub struct InlineSuspend;

impl Suspend for InlineSuspend {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()> {
        job();
        Box::pin(std::future::ready(()))
    }
}

/// Run `f` with the terminal suspended and return its result.
pub async fn suspended<R: Send + 'static>(
    s: &dyn Suspend,
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    let slot = Arc::new(Mutex::new(None));
    let put = Arc::clone(&slot);
    s.run(Box::new(move || {
        *put.lock().unwrap_or_else(PoisonError::into_inner) = Some(f());
    }))
    .await;
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

// ------------------------------------------------------------------ runtime

/// Everything flows need from the environment besides the cluster.
#[derive(Clone)]
pub struct Runtime {
    /// How to give the terminal to a child process.
    pub suspend: Arc<dyn Suspend>,
    /// How to start plugin processes.
    pub runner: Arc<dyn Runner>,
    /// The editor command line (`$KUBE_EDITOR`, `$EDITOR`, `vi`).
    pub editor: String,
    /// Loaded plugins.
    pub plugins: Arc<PluginSet>,
    /// The key bindings, for footer hints and help.
    pub keys: Arc<Keys>,
    /// Where edits that did not reach the cluster are kept.
    pub drafts: Drafts,
    /// Plugins that already got their one-time warning.
    pub warned: Arc<Mutex<std::collections::HashSet<String>>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            suspend: Arc::new(InlineSuspend),
            runner: Arc::new(SystemRunner),
            editor: crate::editor::resolve_editor(|k| std::env::var(k).ok()),
            plugins: Arc::new(PluginSet::default()),
            keys: Arc::default(),
            drafts: Drafts::default(),
            warned: Arc::default(),
        }
    }
}

// --------------------------------------------------------------------- io

type Waiting = HashMap<u64, oneshot::Sender<Option<DialogValue>>>;

/// Matches dialog answers (sent by the root) to the flows waiting for them.
#[derive(Default)]
pub struct DialogBroker {
    inner: Mutex<(u64, Waiting)>,
}

impl DialogBroker {
    fn register(&self) -> (u64, oneshot::Receiver<Option<DialogValue>>) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.0 += 1;
        let token = g.0;
        let (tx, rx) = oneshot::channel();
        g.1.insert(token, tx);
        (token, rx)
    }

    fn cancel_all(&self) {
        // Dropping the senders wakes the waiting flows with "cancelled".
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .clear();
    }

    /// Deliver the answer of dialog `token`. Unknown tokens are ignored.
    pub fn resolve(&self, token: u64, value: Option<DialogValue>) {
        let tx = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .remove(&token);
        if let Some(tx) = tx {
            let _ = tx.send(value);
        }
    }
}

/// Channels a flow talks through.
#[derive(Clone)]
pub struct Io {
    ui: UnboundedSender<UiCmd>,
    actions: UnboundedSender<Action>,
    broker: Arc<DialogBroker>,
    /// Session counter, bumped by [`Io::reset`].
    epoch: Arc<AtomicU64>,
    /// The session this `Io` belongs to.
    born: u64,
    /// The live read-only switch, shared by every flow.
    gate: Arc<AtomicBool>,
    /// This flow has told the root to hold keys back ([`UiCmd::Busy`]).
    busy: Arc<AtomicBool>,
}

/// First line of `s`, with a count of the rest: the flash line is one line.
pub fn one_line(s: &str) -> String {
    let mut lines = s.lines();
    let first = lines.next().unwrap_or_default().to_owned();
    match lines.count() {
        0 => first,
        n => format!("{first} (+{n} more)"),
    }
}

impl Io {
    /// A new `Io`.
    pub fn new(ui: UnboundedSender<UiCmd>, actions: UnboundedSender<Action>) -> Self {
        Self {
            ui,
            actions,
            broker: Arc::default(),
            epoch: Arc::default(),
            born: 0,
            gate: Arc::default(),
            busy: Arc::default(),
        }
    }

    /// A handle for a new flow, tied to the current cluster session.
    fn for_flow(&self) -> Self {
        Self {
            born: self.epoch.load(Ordering::SeqCst),
            busy: Arc::default(),
            ..self.clone()
        }
    }

    /// The cluster session changed: cancel open dialogs, and make flows started
    /// before now unable to get a confirmation (their client is the old one).
    pub fn reset(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.broker.cancel_all();
    }

    pub(crate) fn stale(&self) -> bool {
        self.born != self.epoch.load(Ordering::SeqCst)
    }

    /// The one read-only gate: every flow that changes the cluster asks it
    /// right before it does, after its last dialog. `read_only` is what the
    /// flow was started with; the live switch counts too. `false`, with the
    /// reason shown, when `what` may not run.
    pub fn writable(&self, read_only: bool, what: &str) -> bool {
        let locked = read_only || self.gate.load(Ordering::SeqCst);
        if locked {
            self.error(format!("read-only mode: {what} is disabled"));
        }
        !locked
    }

    /// Show `dialog` and wait for the answer; `None` when cancelled.
    pub async fn ask(&self, dialog: impl Dialog + 'static) -> Option<DialogValue> {
        if self.stale() {
            return None;
        }
        let (token, rx) = self.broker.register();
        // The dialog takes over the keyboard from here.
        self.busy.store(false, Ordering::SeqCst);
        let _ = self.ui.send(UiCmd::Dialog {
            token,
            dialog: Box::new(dialog),
        });
        let _ = self.actions.send(Action::Render);
        rx.await.ok().flatten().filter(|_| !self.stale())
    }

    /// Show a dialog that stays while a job runs. The receiver completes when
    /// the user dismisses it (or the session changes); [`Io::close`] takes it
    /// away. `None` when this flow is from an older session.
    pub(crate) fn watch(
        &self,
        dialog: impl Dialog + 'static,
    ) -> Option<(u64, oneshot::Receiver<Option<DialogValue>>)> {
        if self.stale() {
            return None;
        }
        let (token, rx) = self.broker.register();
        self.busy.store(false, Ordering::SeqCst);
        self.ui(UiCmd::Dialog {
            token,
            dialog: Box::new(dialog),
        });
        Some((token, rx))
    }

    /// Take a [`Io::watch`] dialog away.
    pub(crate) fn close(&self, token: u64) {
        self.broker.resolve(token, None);
        self.ui(UiCmd::CloseDialog(token));
    }

    /// Answer a dialog (called by the controller).
    pub fn answer(&self, token: u64, value: Option<DialogValue>) {
        self.broker.resolve(token, value);
    }

    /// Hold keys back until [`Io::idle`] or the next dialog.
    pub(crate) fn hold_keys(&self) {
        self.busy.store(true, Ordering::SeqCst);
        self.ui(UiCmd::Busy(true));
    }

    /// Release the keys, if this flow still holds them.
    pub fn idle(&self) {
        if self.busy.swap(false, Ordering::SeqCst) {
            self.ui(UiCmd::Busy(false));
        }
    }

    /// Informational flash.
    pub fn status(&self, s: impl AsRef<str>) {
        let _ = self.actions.send(Action::Status(one_line(s.as_ref())));
    }

    /// Error flash.
    pub fn error(&self, s: impl AsRef<str>) {
        let _ = self.actions.send(Action::Error(one_line(s.as_ref())));
    }

    /// Ask for a redraw.
    pub(crate) fn redraw(&self) {
        let _ = self.actions.send(Action::Render);
    }

    /// Send a UI command and ask for a redraw.
    pub fn ui(&self, c: UiCmd) {
        let _ = self.ui.send(c);
        let _ = self.actions.send(Action::Render);
    }

    /// Flash the result of an operation.
    pub fn report(&self, r: &OpResult) {
        match r {
            Ok(o) => self.status(outcome_text(o)),
            Err(e) => self.error(e.to_string()),
        }
    }

    /// Flash the results of one operation per target.
    pub fn report_many(&self, results: &[(String, OpResult)]) {
        if let [(_, r)] = results {
            return self.report(r);
        }
        let failed: Vec<String> = results
            .iter()
            .filter_map(|(t, r)| r.as_ref().err().map(|e| format!("{t}: {e}")))
            .collect();
        let ok = results.len() - failed.len();
        if failed.is_empty() {
            let first = results
                .iter()
                .find_map(|(_, r)| r.as_ref().ok())
                .map(outcome_text)
                .unwrap_or_default();
            self.status(format!("{ok}/{} done; {first}", results.len()));
        } else {
            self.error(format!(
                "{ok}/{} done; {}",
                results.len(),
                failed.join("; ")
            ));
        }
    }
}

fn outcome_text(o: &OpOutcome) -> String {
    if o.warnings.is_empty() {
        o.message.clone()
    } else {
        format!("{} (warning: {})", o.message, o.warnings.join("; "))
    }
}

// ----------------------------------------------------------------- view ctx

/// What the controller knows about the view a key was pressed in.
#[derive(Clone)]
pub struct ViewCtx {
    /// The unique GVR of the TUI view (hints are addressed by it).
    pub view_gvr: Gvr,
    /// The resource the rows are objects of.
    pub gvr: Gvr,
    /// How the resource renders; `None` for server-table fallbacks.
    pub descriptor: Option<Arc<Descriptor>>,
    /// Namespace of the view's scope, `None` for all namespaces / cluster scope.
    pub scope_ns: Option<String>,
    /// The objects the view shows.
    pub store: Arc<Mutex<Store>>,
    /// API client.
    pub client: Client,
    /// The kinds the cluster serves.
    pub discovery: Arc<Discovery>,
    /// RBAC cache.
    pub access: Arc<AccessCache>,
    /// `--readonly`.
    pub read_only: bool,
    /// Singular name from discovery (plugin scopes).
    pub singular: String,
    /// Short names from discovery plus user aliases (plugin scopes).
    pub short_names: Vec<String>,
    /// Context facts for plugin variables.
    pub cluster: ClusterInfo,
    /// False for contexts/aliases/help tables and container lists.
    pub plain: bool,
    /// Container lists: `(namespace, name)` of the pod. `gvr` is then pods and
    /// the selected row names a container.
    pub pod: Option<(String, String)>,
    /// Shell and port-forward settings.
    pub exec: crate::shell::ExecEnv,
    /// Mixed-kind views: one context per kind shown (this one is a copy of the
    /// first). Empty in every other view.
    pub peers: Arc<[ViewCtx]>,
}

impl ViewCtx {
    /// The contexts this view acts through: one per kind of a mixed view.
    fn kinds(&self) -> &[ViewCtx] {
        if self.peers.is_empty() {
            std::slice::from_ref(self)
        } else {
            &self.peers
        }
    }

    /// The context of the kind `key` is a row of (`self` outside mixed views);
    /// `None` for a row of another view, which must not be acted on with this
    /// view's kind.
    fn of_row(&self, key: &ObjectKey) -> Option<&ViewCtx> {
        if *key.gvr != self.view_gvr {
            return self
                .peers
                .iter()
                .find(|c| crate::multi::row_kind(&self.view_gvr, key) == Some(&c.gvr.to_string()));
        }
        if self.peers.is_empty() {
            return Some(self);
        }
        let kind = crate::multi::row_kind(&self.view_gvr, key)?;
        self.peers.iter().find(|c| c.gvr.to_string() == kind)
    }

    /// What actions are offered by: the kind's descriptor, or for a resource
    /// table without one (the server renders its columns) the generic actions
    /// that need none.
    fn action_descriptor(&self) -> Option<Arc<Descriptor>> {
        if let Some(d) = &self.descriptor {
            return Some(d.clone());
        }
        if !self.plain {
            return None;
        }
        let namespaced = self.discovery.get(&self.gvr).is_none_or(|i| i.namespaced);
        Some(Arc::new(generic_descriptor(&self.gvr, namespaced)))
    }

    /// The whole object of a row. The store holds it only for kinds whose
    /// rows are rendered from whole objects; secrets, config maps and tables
    /// without a descriptor keep less (#4248), so those are fetched.
    async fn object(&self, ns: Option<&str>, name: &str) -> Result<Arc<Value>, String> {
        let whole = self
            .descriptor
            .as_ref()
            .is_some_and(|d| d.source() == DataSource::Full);
        if !whole {
            let fetched = cluster::fetch_object(&self.client, &self.gvr, ns, name).await;
            return fetched.map(Arc::new);
        }
        let st = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        st.get(&(ns.map(str::to_owned), name.to_owned()))
            .map(|o| Arc::new(o.value()))
            .ok_or_else(|| {
                let at = ns.map(|n| format!("{n}/")).unwrap_or_default();
                format!("{at}{name} is gone")
            })
    }

    fn scope_ctx(&self) -> ScopeCtx<'_> {
        // The `Display` of a GVR is the `gvr_string` plugin scopes use.
        if self.pod.is_some() {
            // k9s: a container list answers to `containers` only.
            return ScopeCtx {
                resource_plural: "containers",
                resource_singular: "container",
                short_names: &[],
                gvr_string: "",
                is_container_view: true,
            };
        }
        ScopeCtx {
            resource_plural: &self.gvr.resource,
            resource_singular: &self.singular,
            short_names: &self.short_names,
            gvr_string: "",
            is_container_view: false,
        }
    }

    /// The actions this view offers: a container list only the ones that make
    /// sense for one container (k9s `view/container.go`).
    async fn actions(
        &self,
        desc: &Descriptor,
        ns: Option<&str>,
        read_only: bool,
    ) -> Vec<(ActionDef, ActionState)> {
        let mut acts = resolve_actions(desc, ns, read_only, &self.access).await;
        if self.pod.is_some() {
            acts.retain(|(a, _)| CONTAINER_ACTIONS.contains(&a.id));
        }
        acts
    }
}

/// What can be done to an object of a kind without a descriptor.
pub fn generic_descriptor(gvr: &Gvr, namespaced: bool) -> Descriptor {
    let mut generic = Descriptor::new(gvr.clone(), namespaced, Vec::new());
    generic.capabilities = vec![Capability::Yaml, Capability::Edit, Capability::Delete];
    generic
}

/// `(verb, gvr, namespace)` of one RBAC question.
type Question = (String, Gvr, Option<String>);

/// [`available_actions`] with real (async, cached) RBAC answers.
pub async fn resolve_actions(
    desc: &Descriptor,
    ns: Option<&str>,
    read_only: bool,
    access: &AccessCache,
) -> Vec<(ActionDef, ActionState)> {
    let asked: RefCell<Vec<Question>> = RefCell::new(Vec::new());
    let _ = available_actions(desc, ns, read_only, |v, g, n| {
        asked
            .borrow_mut()
            .push((v.to_owned(), g.clone(), n.map(str::to_owned)));
        true
    });
    let mut asked = asked.into_inner();
    asked.sort();
    asked.dedup();
    let answers = join_all(
        asked
            .iter()
            .map(|(v, g, n)| access.can_i(v, g, n.as_deref())),
    )
    .await;
    let table: HashMap<Question, bool> = asked.into_iter().zip(answers).collect();
    available_actions(desc, ns, read_only, |v, g, n| {
        table
            .get(&(v.to_owned(), g.clone(), n.map(str::to_owned)))
            .copied()
            .unwrap_or(true)
    })
}

/// What a key is bound to in a view.
#[derive(Debug, Clone)]
enum Bound {
    Action(ActionDef, ActionState),
    Plugin(String),
}

/// Actions offered on the rows of a container list.
const CONTAINER_ACTIONS: &[&str] = &[
    "shell",
    "attach",
    "logs",
    "logs_previous",
    "port_forward",
    "debug",
    "transfer",
];

/// Actions whose flow opens a dialog at once, which takes over the held keys.
/// Every other action releases them before it starts.
const DIALOG_FIRST: &[&str] = &[
    "delete",
    "kill",
    "restart",
    "trigger",
    "cordon",
    "uncordon",
    "scale",
    "set_image",
    "rollback",
    "drain",
    "shell",
    "attach",
    "port_forward",
    "debug",
    "transfer",
];

/// Actions that have a flow in this module.
const IMPLEMENTED: &[&str] = &[
    // Read-only views; the UI root routes their keys itself.
    "decode",
    "logs",
    "logs_previous",
    "delete",
    "kill",
    "sanitize",
    "scale",
    "restart",
    "set_image",
    "rollback",
    "trigger",
    "suspend",
    "cordon",
    "uncordon",
    "drain",
    "edit",
    "shell",
    "attach",
    "port_forward",
    "debug",
    "transfer",
    "create",
    "show_node",
    "show_forwards",
    "jump_owner",
    "replicasets",
    "sanitize",
    "used_by",
];

/// The `gvr_string` plugin scopes match against.
/// A key taken over by an `override: true` plugin: on every row (`None`), or in
/// a mixed view on the rows of one kind.
pub type Override = (Option<String>, Key);

/// Does one of `overrides` take `key` on the row `selected` of the view `view`?
pub fn overridden(
    overrides: &[Override],
    view: &Gvr,
    selected: Option<&ObjectKey>,
    key: Key,
) -> bool {
    let kind = selected.and_then(|k| crate::multi::row_kind(view, k));
    overrides
        .iter()
        .any(|(of, k)| *k == key && of.as_deref().is_none_or(|of| kind == Some(of)))
}

fn scope_gvr(ctx: &ViewCtx) -> String {
    if ctx.pod.is_some() {
        k9rs_resources::Registry::containers_gvr().to_string()
    } else {
        ctx.gvr.to_string()
    }
}

fn bindings(ctx: &ViewCtx, rt: &Runtime, acts: &[(ActionDef, ActionState)]) -> Vec<(Key, Bound)> {
    let gvr = scope_gvr(ctx);
    let mut sc = ctx.scope_ctx();
    sc.gvr_string = &gvr;
    let mut out: Vec<(Key, Bound)> = Vec::new();
    // Plugins first: `plugins_for` only returns the ones that may bind here
    // (non-overriding built-in clashes are already dropped).
    for e in rt.plugins.plugins_for(&sc, ctx.read_only) {
        if let Some(k) = single_key(e.shortcut.as_str()) {
            out.push((k, Bound::Plugin(e.name.clone())));
        }
    }
    for (def, state) in acts {
        for k in def.default_keys {
            if let Some(k) = single_key(k) {
                out.push((k, Bound::Action(*def, state.clone())));
            }
        }
    }
    out
}

/// May this press run `bound`?
fn reaches(press: &Press, bound: &Bound) -> bool {
    match bound {
        Bound::Action(def, _) => press.allows(def.id),
        Bound::Plugin(_) => press.plugins,
    }
}

fn lookup(binds: &[(Key, Bound)], key: Key) -> Option<&Bound> {
    let key = normalize(key);
    binds.iter().find(|(k, _)| *k == key).map(|(_, b)| b)
}

// ------------------------------------------------------------------ service

/// Owned by the controller: runs flows on background tasks.
pub struct ActionService {
    io: Io,
    rt: Runtime,
}

impl ActionService {
    /// A service talking through `ui` and `actions`.
    pub fn new(ui: UnboundedSender<UiCmd>, actions: UnboundedSender<Action>, rt: Runtime) -> Self {
        Self {
            io: Io::new(ui, actions),
            rt,
        }
    }

    /// The switch [`Io::writable`] reads. The controller owns its value; the
    /// xray tree shares it.
    pub fn read_only_gate(&self) -> Arc<AtomicBool> {
        self.io.gate.clone()
    }

    /// What suspends the UI.
    pub fn suspender(&self) -> Arc<dyn Suspend> {
        self.rt.suspend.clone()
    }

    /// Replace the runtime (terminal suspender, plugins, editor).
    pub fn set_runtime(&mut self, rt: Runtime) {
        self.rt = rt;
    }

    /// Replace the key bindings (`keymap.yaml` was read again).
    pub fn set_keys(&mut self, keys: Arc<Keys>) {
        self.rt.keys = keys;
    }

    /// Replace the loaded plugins (another context, or changed files).
    pub fn set_plugins(&mut self, plugins: Arc<PluginSet>) {
        self.rt.plugins = plugins;
    }

    /// Dialog channel and runtime for a flow that lives elsewhere (helm) and
    /// always opens a dialog: keys are held back until that first dialog.
    pub fn flow_holding_keys(&self) -> (Io, Runtime) {
        let io = self.io.for_flow();
        io.hold_keys();
        (io, self.rt.clone())
    }

    /// Deliver a dialog answer to the flow waiting for it.
    pub fn answer(&self, token: u64, value: Option<DialogValue>) {
        self.io.answer(token, value);
    }

    /// Handle a key pressed in `ctx`'s table. Spawns; never blocks the controller.
    pub fn on_key(&self, ctx: ViewCtx, press: Press, sel: Selection) {
        let (io, rt) = (self.io.for_flow(), self.rt.clone());
        // In a mixed view the row under the cursor says which kind acts.
        let ctx = match &sel.key {
            Some(key) => match ctx.of_row(key) {
                Some(c) => ViewCtx {
                    peers: ctx.peers.clone(),
                    ..c.clone()
                },
                None => return self.io.error("this row's kind is not ready yet"),
            },
            None => ctx,
        };
        if sel.key.is_some() && ctx.action_descriptor().is_some() && could_be_bound(&rt, press.key)
        {
            // Sent from here, before any waiting, so no later key slips through.
            io.hold_keys();
        }
        tokio::spawn(async move {
            dispatch(&ctx, &rt, &io, &press, &sel).await;
            io.idle();
        });
    }

    /// The keys of the `override: true` plugins of `ctx`'s view.
    pub fn override_keys(&self, ctx: &ViewCtx) -> Vec<Override> {
        let mut keys = Vec::new();
        let mixed = !ctx.peers.is_empty();
        for ctx in ctx.kinds() {
            if ctx.action_descriptor().is_none() {
                continue;
            }
            let gvr = scope_gvr(ctx);
            let mut sc = ctx.scope_ctx();
            sc.gvr_string = &gvr;
            let kind = mixed.then(|| ctx.gvr.to_string());
            keys.extend(
                self.rt
                    .plugins
                    .plugins_for(&sc, ctx.read_only)
                    .into_iter()
                    .filter(|e| e.plugin.override_)
                    .filter_map(|e| single_key(e.shortcut.as_str()))
                    .map(|key| (kind.clone(), key)),
            );
        }
        keys.dedup();
        keys
    }

    /// The channels and environment of a new flow that is not an action.
    pub fn flow(&self) -> (Io, Runtime) {
        (self.io.for_flow(), self.rt.clone())
    }

    /// The key bindings.
    pub fn keys(&self) -> Arc<Keys> {
        self.rt.keys.clone()
    }

    /// Forget flows of the previous cluster session (context switch).
    pub fn reset(&self) {
        self.io.reset();
    }

    /// Recompute the footer hints of `ctx`'s view (for a mixed view, those of
    /// all its kinds).
    pub fn refresh_hints(&self, ctx: ViewCtx) {
        let (io, rt) = (self.io.clone(), self.rt.clone());
        tokio::spawn(async move {
            // Plugins of every kind first: the footer is one line, so what the
            // user configured must not be the part that is cut off.
            let mut hints: Vec<KeyHint> = Vec::new();
            for kind in ctx.kinds() {
                if kind.action_descriptor().is_some() {
                    add_hints(&mut hints, plugin_hints(kind, &rt));
                }
            }
            for kind in ctx.kinds() {
                if let Some(desc) = kind.action_descriptor() {
                    let acts = kind
                        .actions(&desc, kind.scope_ctx_ns(), kind.read_only)
                        .await;
                    add_hints(&mut hints, action_hints(&rt, &acts));
                }
                add_hints(&mut hints, crate::shell::extra_hints(kind, &rt.keys));
            }
            // Stable: refused ones go last, the first a narrow footer drops.
            hints.sort_by_key(|h| h.denied);
            if hints.is_empty() {
                return;
            }
            io.ui(UiCmd::Hints {
                view: ctx.view_gvr.clone(),
                hints,
            });
        });
    }
}

impl ViewCtx {
    fn scope_ctx_ns(&self) -> Option<&str> {
        self.scope_ns.as_deref()
    }
}

/// Might `key` start an action or a plugin?
fn could_be_bound(rt: &Runtime, key: Key) -> bool {
    let key = Some(normalize(key));
    ACTIONS
        .iter()
        .flat_map(|a| a.default_keys)
        .any(|k| single_key(k) == key)
        || rt
            .plugins
            .entries()
            .iter()
            .any(|e| single_key(e.shortcut.as_str()) == key)
}

/// Footer hints of the plugins that bind in `ctx`.
fn plugin_hints(ctx: &ViewCtx, rt: &Runtime) -> Vec<KeyHint> {
    let gvr = scope_gvr(ctx);
    let mut sc = ctx.scope_ctx();
    sc.gvr_string = &gvr;
    rt.plugins
        .plugins_for(&sc, ctx.read_only)
        .into_iter()
        .map(|e| {
            let desc = if e.plugin.description.is_empty() {
                e.name.clone()
            } else {
                e.plugin.description.clone()
            };
            KeyHint::new(e.shortcut.as_str().to_lowercase(), desc)
        })
        .collect()
}

/// Footer hints of the implemented actions; those RBAC refuses are greyed out,
/// and come last so that they are the first a narrow footer drops.
fn action_hints(rt: &Runtime, acts: &[(ActionDef, ActionState)]) -> Vec<KeyHint> {
    let mut hints: Vec<KeyHint> = acts
        .iter()
        .filter(|(a, _)| IMPLEMENTED.contains(&a.id))
        .filter_map(|(a, s)| {
            let key = rt.keys.first(crate::keys::Scope::Table, a.id)?;
            let hint = KeyHint::new(key, a.label.to_lowercase());
            match s {
                ActionState::Enabled => Some(hint),
                ActionState::Disabled(_) => Some(hint.denied()),
            }
        })
        .collect();
    hints.sort_by_key(|h| h.denied);
    hints
}

/// Add the hints of `more` that `hints` lacks. One that any kind of a mixed
/// view allows is not greyed out.
fn add_hints(hints: &mut Vec<KeyHint>, more: impl IntoIterator<Item = KeyHint>) {
    for hint in more {
        match hints
            .iter_mut()
            .find(|h| h.key == hint.key && h.desc == hint.desc)
        {
            Some(known) => known.denied &= hint.denied,
            None => hints.push(hint),
        }
    }
}

async fn dispatch(ctx: &ViewCtx, rt: &Runtime, io: &Io, press: &Press, sel: &Selection) {
    let key = press.key;
    if crate::shell::on_key(ctx, rt, io, press, sel).await {
        return;
    }
    // The key was pressed with no row under the cursor (rows still on their
    // way, or filtered out): say so rather than ignore it.
    if sel.key.is_none()
        && let Some(what) = needs_row(ctx, rt, press).await
    {
        io.status(no_row(&what));
        return;
    }
    let Some(desc) = &ctx.action_descriptor() else {
        return;
    };
    let ns = ctx
        .pod
        .as_ref()
        .map(|(ns, _)| ns.as_str())
        .or(match &sel.key {
            Some(row) => row.namespace.as_deref(),
            None => ctx.scope_ns.as_deref(),
        });
    let acts = ctx.actions(desc, ns, ctx.read_only).await;
    let mut binds = bindings(ctx, rt, &acts);
    binds.retain(|(_, b)| reaches(press, b));
    // Marked rows of other kinds: the cursor's kind need not have the action.
    if lookup(&binds, key).is_none() && !sel.marked.is_empty() {
        for kind in ctx.peers.iter() {
            let row = sel
                .marked
                .iter()
                .find(|k| ctx.of_row(k).is_some_and(|c| c.gvr == kind.gvr));
            let (Some(row), Some(desc)) = (row, kind.action_descriptor()) else {
                continue;
            };
            let acts = kind
                .actions(&desc, row.namespace.as_deref(), kind.read_only)
                .await;
            let other = bindings(kind, rt, &acts);
            if let Some(Bound::Action(def, ActionState::Enabled)) = lookup(&other, key)
                && is_multi(def.id)
                && press.allows(def.id)
            {
                run_action(ctx, rt, io, def, sel).await;
                return;
            }
        }
    }
    match lookup(&binds, key) {
        // Needs no row: an empty table is where one creates.
        Some(Bound::Action(def, ActionState::Enabled)) if def.id == "create" => {
            io.hold_keys();
            crate::create::from_table(ctx, rt, io).await;
        }
        // Acts on the view's pods, whatever the cursor is on.
        Some(Bound::Action(def, ActionState::Enabled)) if def.id == "sanitize" => {
            io.hold_keys();
            crate::sanitize::run(ctx, io).await;
        }
        _ if sel.key.is_none() => {}
        Some(Bound::Plugin(name)) => {
            plugin_exec::run_plugin(ctx, rt, io, name, sel).await;
        }
        Some(Bound::Action(def, ActionState::Enabled)) => run_action(ctx, rt, io, def, sel).await,
        Some(Bound::Action(
            def,
            ActionState::Disabled(DisabledReason::Forbidden { verb, resource }),
        )) => {
            io.error(format!(
                "{} is not allowed: you cannot {verb} {resource}",
                def.label
            ));
        }
        None if ctx.read_only => {
            // Was it a mutating action? Ask the table again without read-only.
            let all = ctx.actions(desc, ns, false).await;
            let mut binds = bindings(ctx, rt, &all);
            binds.retain(|(_, b)| reaches(press, b));
            if let Some(Bound::Action(def, _)) = lookup(&binds, key)
                && def.mutating
            {
                io.error(format!("read-only mode: {} is disabled", def.label));
            }
        }
        None => {}
    }
}

/// The flash for a key that acts on a row, pressed when none is selected.
pub(crate) fn no_row(what: &str) -> String {
    format!("{what}: no row is selected, nothing done")
}

/// The name of the action or plugin `press` stands for, if it needs a row.
/// In a mixed view any of the kinds may be the one that has it: there is no row
/// to say which.
async fn needs_row(ctx: &ViewCtx, rt: &Runtime, press: &Press) -> Option<String> {
    for kind in ctx.kinds() {
        let Some(desc) = kind.action_descriptor() else {
            continue;
        };
        let ns = kind.scope_ns.as_deref();
        let acts = kind.actions(&desc, ns, kind.read_only).await;
        let mut binds = bindings(kind, rt, &acts);
        binds.retain(|(_, b)| reaches(press, b));
        match lookup(&binds, press.key) {
            Some(Bound::Action(def, _)) if !matches!(def.id, "create" | "sanitize") => {
                return Some(def.label.to_owned());
            }
            Some(Bound::Plugin(name)) => return Some(name.clone()),
            _ => {}
        }
    }
    None
}

// -------------------------------------------------------------------- flows

/// One object an action applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Namespace (`None` for cluster-scoped kinds).
    pub ns: Option<String>,
    /// Name.
    pub name: String,
    /// UID of the object the row showed when the action was chosen; deletes
    /// are bound to it.
    pub uid: Option<String>,
}

impl Target {
    fn of(k: &ObjectKey) -> Self {
        Self {
            ns: k.namespace.clone(),
            name: k.name.clone(),
            uid: None,
        }
    }

    /// Note the UID of the object `ctx` holds under this name. Called before
    /// any dialog, during which the name may pass to another object.
    fn with_uid(mut self, ctx: &ViewCtx) -> Self {
        let found = ctx
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(self.ns.clone(), self.name.clone()))
            .cloned();
        self.uid = found.and_then(|o| str_at(&o.value(), "/metadata/uid").map(str::to_owned));
        self
    }

    fn label(&self) -> String {
        match &self.ns {
            Some(ns) => format!("{ns}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

fn targets(sel: &Selection, multi: bool) -> Vec<Target> {
    if multi && !sel.marked.is_empty() {
        return sel.marked.iter().map(Target::of).collect();
    }
    sel.key.iter().map(Target::of).collect()
}

fn describe_targets(gvr: &Gvr, ts: &[Target]) -> Vec<String> {
    let kind = gvr.resource.trim_end_matches('s');
    let mut lines = vec![match ts {
        [t] => format!("{kind} {}", t.label()),
        _ => format!("{} {}", ts.len(), gvr.resource),
    }];
    if ts.len() > 1 {
        lines.extend(ts.iter().take(6).map(|t| format!("  {}", t.label())));
        if ts.len() > 6 {
            lines.push(format!("  … and {} more", ts.len() - 6));
        }
    }
    lines
}

/// Actions that apply to every marked row.
fn is_multi(id: &str) -> bool {
    matches!(
        id,
        "delete" | "kill" | "restart" | "cordon" | "uncordon" | "trigger"
    )
}

/// The targets of one kind, with the context that acts on them.
type Group<'a> = (&'a ViewCtx, Vec<Target>);

/// Sort the rows `def` applies to into groups of one kind each. In a mixed view
/// rows whose kind does not offer the action (or does not allow it) are left out
/// and named in the second value.
async fn groups<'a>(
    ctx: &'a ViewCtx,
    def: &ActionDef,
    sel: &Selection,
) -> (Vec<Group<'a>>, Vec<String>) {
    if ctx.peers.is_empty() {
        let ts = targets(sel, true).into_iter().map(|t| t.with_uid(ctx));
        return (vec![(ctx, ts.collect())], Vec::new());
    }
    let keys: Vec<&ObjectKey> = if sel.marked.is_empty() {
        sel.key.iter().collect()
    } else {
        sel.marked.iter().collect()
    };
    let mut out: Vec<Group<'a>> = Vec::new();
    let mut skipped = Vec::new();
    for key in keys {
        let Some(kind) = ctx.of_row(key) else {
            continue;
        };
        let t = Target::of(key);
        // Asked per row; the answers are cached.
        let offered = match kind.action_descriptor() {
            Some(desc) => kind
                .actions(&desc, t.ns.as_deref(), kind.read_only)
                .await
                .iter()
                .any(|(a, s)| a.id == def.id && *s == ActionState::Enabled),
            None => false,
        };
        if !offered {
            let kind = kind.gvr.resource.trim_end_matches('s');
            skipped.push(format!("skipped (not possible): {kind} {}", t.label()));
            continue;
        }
        let t = t.with_uid(kind);
        match out.iter_mut().find(|(c, _)| c.gvr == kind.gvr) {
            Some((_, ts)) => ts.push(t),
            None => out.push((kind, vec![t])),
        }
    }
    (out, skipped)
}

/// The confirmation lines for `groups`: a headline, then the objects.
fn describe_groups(groups: &[Group<'_>]) -> Vec<String> {
    if let [(ctx, ts)] = groups {
        return describe_targets(&ctx.gvr, ts);
    }
    let all: Vec<String> = groups
        .iter()
        .flat_map(|(ctx, ts)| {
            let kind = ctx.gvr.resource.trim_end_matches('s');
            ts.iter().map(move |t| format!("  {kind} {}", t.label()))
        })
        .collect();
    let mut lines = vec![format!("{} objects", all.len())];
    let more = all.len().saturating_sub(12);
    lines.extend(all.into_iter().take(12));
    if more > 0 {
        lines.push(format!("  … and {more} more"));
    }
    lines
}

/// What the result list calls a target.
fn result_label(groups: &[Group<'_>], ctx: &ViewCtx, t: &Target) -> String {
    if groups.len() == 1 {
        return t.label();
    }
    format!("{} {}", ctx.gvr.resource.trim_end_matches('s'), t.label())
}

async fn run_action(ctx: &ViewCtx, rt: &Runtime, io: &Io, def: &ActionDef, sel: &Selection) {
    let multi = is_multi(def.id);
    if !DIALOG_FIRST.contains(&def.id) {
        io.idle();
    }
    if multi {
        let (groups, skipped) = groups(ctx, def, sel).await;
        if groups.iter().all(|(_, ts)| ts.is_empty()) {
            return;
        }
        return match def.id {
            "delete" => delete(io, &groups, &skipped).await,
            "kill" => simple_confirm(io, def, &groups, &skipped, "grace period 0").await,
            _ => simple_confirm(io, def, &groups, &skipped, "").await,
        };
    }
    let ts = targets(sel, false);
    let Some(first) = ts.first() else { return };
    match def.id {
        "scale" => scale(ctx, io, first).await,
        "set_image" => set_image(ctx, io, first).await,
        "rollback" => rollback(ctx, io, first).await,
        "suspend" => suspend(ctx, io, first).await,
        "drain" => drain(ctx, io, first).await,
        "shell" | "attach" | "port_forward" => {
            // In a container list the row names a container of `ctx.pod`.
            let (ns, pod, container) = match &ctx.pod {
                Some((ns, pod)) => (ns.as_str(), pod.as_str(), Some(first.name.as_str())),
                None => (
                    first.ns.as_deref().unwrap_or_default(),
                    first.name.as_str(),
                    None,
                ),
            };
            if def.id == "port_forward" {
                crate::pf::forward_object(ctx, io, &ctx.gvr, ns, pod, container).await;
                return;
            }
            let mode = if def.id == "shell" {
                crate::shell::Mode::Shell
            } else {
                crate::shell::Mode::Attach
            };
            let container = container.map(str::to_owned);
            crate::shell::open(ctx, rt, io, mode, ns, pod, container).await;
        }
        "debug" | "transfer" => {
            let (ns, pod, container) = match &ctx.pod {
                Some((ns, pod)) => (ns.as_str(), pod.as_str(), Some(first.name.as_str())),
                None => (
                    first.ns.as_deref().unwrap_or_default(),
                    first.name.as_str(),
                    None,
                ),
            };
            if def.id == "debug" {
                crate::debug::open(ctx, rt, io, ns, pod, container).await;
            } else {
                let env = crate::cp::CopyEnv {
                    client: ctx.client.clone(),
                    access: ctx.access.clone(),
                    read_only: ctx.read_only,
                    namespace: ns.to_owned(),
                };
                crate::cp::dialog(&env, io, ns, pod, container).await;
            }
        }
        "edit" => edit(ctx, rt, io, first).await,
        // Opened by the root as `CtlMsg::Select`; nothing to run here.
        "yaml" | "describe" | "decode" | "logs" | "logs_previous" => {}
        _ => io.status(format!("{} is not implemented yet", def.label)),
    }
}

async fn edit(ctx: &ViewCtx, rt: &Runtime, io: &Io, t: &Target) {
    if !io.writable(ctx.read_only, "edit") {
        return;
    }
    let ns = t.ns.as_deref();
    let obj = match ctx.object(ns, &t.name).await {
        Ok(o) => (*o).clone(),
        Err(e) => return io.error(e),
    };
    let slot = rt.drafts.slot(&[
        ctx.cluster.context.as_deref().unwrap_or_default(),
        "edit",
        &ctx.gvr.to_string(),
        ns.unwrap_or_default(),
        &t.name,
    ]);
    crate::editor::edit_object(&ctx.client, rt, io, &ctx.gvr, ns, obj, &slot).await;
}

/// Deletes that need something typed back: several objects at once, or one
/// that takes much with it.
fn needs_type_name(gvr: &Gvr, count: usize) -> bool {
    count > 1 || high_blast_radius(gvr)
}

fn parse_propagation(s: Option<&str>) -> Propagation {
    match s {
        Some("foreground") => Propagation::Foreground,
        Some("orphan") => Propagation::Orphan,
        _ => Propagation::Background,
    }
}

async fn delete(io: &Io, groups: &[Group<'_>], skipped: &[String]) {
    let lines = describe_groups(groups);
    let count: usize = groups.iter().map(|(_, ts)| ts.len()).sum();
    let form = InputDialog::new(
        format!("Delete {}", lines[0]),
        vec![
            FieldSpec::new(
                "propagation",
                "Propagation",
                FieldKind::Dropdown(vec![
                    "background".into(),
                    "foreground".into(),
                    "orphan".into(),
                ]),
            )
            .default_value("background"),
            FieldSpec::new("force", "Force (grace period 0)", FieldKind::Bool),
        ],
    )
    .with_lines(lines[1..].iter().chain(skipped).cloned().collect())
    .destructive("Delete");
    let Some(v) = io.ask(form).await else { return };
    let opts = DeleteOpts {
        propagation: parse_propagation(v.field("propagation")),
        grace_period: None,
        force: v.field("force") == Some("true"),
        uid: None,
    };
    if groups
        .iter()
        .any(|(ctx, _)| needs_type_name(&ctx.gvr, count))
    {
        let expected = match groups.iter().flat_map(|(_, ts)| ts).collect::<Vec<_>>()[..] {
            [t] => t.name.clone(),
            _ => format!("delete {count}"),
        };
        let d = TypeNameDialog::new(
            format!("Confirm delete of {}", lines[0]),
            vec!["This cannot be undone.".to_owned()],
            expected,
        );
        if io.ask(d).await.is_none() {
            return;
        }
    }
    if !io.writable(groups.iter().any(|(c, _)| c.read_only), "delete") {
        return;
    }
    let mut results = Vec::new();
    for (ctx, ts) in groups {
        for t in ts {
            let opts = DeleteOpts {
                uid: t.uid.clone(),
                ..opts.clone()
            };
            let r = ops::delete(&ctx.client, &ctx.gvr, t.ns.as_deref(), &t.name, opts).await;
            results.push((result_label(groups, ctx, t), r));
        }
    }
    io.report_many(&results);
}

async fn simple_confirm(
    io: &Io,
    def: &ActionDef,
    groups: &[Group<'_>],
    skipped: &[String],
    note: &str,
) {
    let mut lines = describe_groups(groups);
    lines.extend(skipped.iter().cloned());
    if !note.is_empty() {
        lines.push(note.to_owned());
    }
    let d = ConfirmDialog::new(def.label, lines);
    if io.ask(d).await.is_none() || !io.writable(groups.iter().any(|(c, _)| c.read_only), def.label)
    {
        return;
    }
    let mut results = Vec::new();
    for (ctx, ts) in groups {
        for t in ts {
            let ns = t.ns.as_deref();
            let r = match def.id {
                "kill" => {
                    let ns = ns.unwrap_or_default();
                    ops::kill(&ctx.client, ns, &t.name, t.uid.as_deref()).await
                }
                "restart" => ops::restart(&ctx.client, &ctx.gvr, ns, &t.name).await,
                "trigger" => {
                    ops::cronjob_trigger(&ctx.client, ns.unwrap_or_default(), &t.name).await
                }
                "cordon" => ops::cordon(&ctx.client, &t.name).await,
                _ => ops::uncordon(&ctx.client, &t.name).await,
            };
            results.push((result_label(groups, ctx, t), r));
        }
    }
    io.report_many(&results);
}

fn replicas_of(obj: &Value) -> i64 {
    obj.pointer("/spec/replicas")
        .and_then(Value::as_i64)
        .unwrap_or(1)
}

async fn scale(ctx: &ViewCtx, io: &Io, t: &Target) {
    let obj = match ctx.object(t.ns.as_deref(), &t.name).await {
        Ok(o) => o,
        Err(e) => return io.error(e),
    };
    let form = InputDialog::new(
        format!(
            "Scale {} {}",
            ctx.gvr.resource.trim_end_matches('s'),
            t.label()
        ),
        vec![
            FieldSpec::new("replicas", "Replicas", FieldKind::Integer { min: Some(0) })
                .default_value(replicas_of(&obj).to_string())
                .required(),
        ],
    );
    let Some(v) = io.ask(form).await else { return };
    let Some(n) = v.field("replicas").and_then(|s| s.parse::<i32>().ok()) else {
        return io.error("replicas must be a whole number");
    };
    if !io.writable(ctx.read_only, "scale") {
        return;
    }
    let r = ops::scale(&ctx.client, &ctx.gvr, t.ns.as_deref(), &t.name, n).await;
    io.report(&r);
}

/// `(container name, image)` of every container of a pod or workload.
pub fn containers_of(obj: &Value) -> Vec<(String, String)> {
    let spec = [
        "/spec",
        "/spec/template/spec",
        "/spec/jobTemplate/spec/template/spec",
    ]
    .iter()
    .find_map(|p| obj.pointer(&format!("{p}/containers")).map(|_| *p))
    .unwrap_or("/spec");
    let mut out = Vec::new();
    for key in ["initContainers", "containers"] {
        if let Some(cs) = obj
            .pointer(&format!("{spec}/{key}"))
            .and_then(Value::as_array)
        {
            for c in cs {
                let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
                let image = c.get("image").and_then(Value::as_str).unwrap_or_default();
                out.push((name.to_owned(), image.to_owned()));
            }
        }
    }
    out
}

async fn set_image(ctx: &ViewCtx, io: &Io, t: &Target) {
    let obj = match ctx.object(t.ns.as_deref(), &t.name).await {
        Ok(o) => o,
        Err(e) => return io.error(e),
    };
    let cs = containers_of(&obj);
    let Some((first_name, first_image)) = cs.first().cloned() else {
        return io.error("no containers found");
    };
    let _ = first_name;
    let form = InputDialog::new(
        format!("Set image of {}", t.label()),
        vec![
            FieldSpec::new(
                "container",
                "Container",
                FieldKind::Dropdown(cs.iter().map(|(n, _)| n.clone()).collect()),
            ),
            FieldSpec::new("image", "Image", FieldKind::Text)
                .default_value(first_image)
                .required(),
        ],
    )
    .with_lines(
        cs.iter()
            .map(|(n, i)| format!("{n}: {i}"))
            .collect::<Vec<_>>(),
    );
    let Some(v) = io.ask(form).await else { return };
    let (Some(c), Some(image)) = (v.field("container"), v.field("image")) else {
        return;
    };
    if !io.writable(ctx.read_only, "set image") {
        return;
    }
    let r = ops::set_image(&ctx.client, &ctx.gvr, t.ns.as_deref(), &t.name, c, image).await;
    io.report(&r);
}

async fn rollback(ctx: &ViewCtx, io: &Io, t: &Target) {
    let ns = t.ns.clone().unwrap_or_default();
    let r = if ctx.gvr.resource == "deployments" {
        let form = InputDialog::new(
            format!("Roll back deployment {}", t.label()),
            vec![
                FieldSpec::new(
                    "revision",
                    "Revision (0 = previous)",
                    FieldKind::Integer { min: Some(0) },
                )
                .default_value("0")
                .required(),
            ],
        )
        .destructive("Roll back");
        let Some(v) = io.ask(form).await else { return };
        let rev = v
            .field("revision")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if !io.writable(ctx.read_only, "rollback") {
            return;
        }
        ops::undo_deployment(&ctx.client, &ns, &t.name, rev).await
    } else {
        let d = ConfirmDialog::new(
            "Rollback",
            vec![format!(
                "Roll the owning deployment back to the revision of replicaset {}?",
                t.label()
            )],
        );
        if io.ask(d).await.is_none() || !io.writable(ctx.read_only, "rollback") {
            return;
        }
        ops::rollback_replicaset(&ctx.client, &ns, &t.name).await
    };
    io.report(&r);
}

async fn suspend(ctx: &ViewCtx, io: &Io, t: &Target) {
    let obj = match ctx.object(t.ns.as_deref(), &t.name).await {
        Ok(o) => o,
        Err(e) => return io.error(e),
    };
    let now = obj
        .pointer("/spec/suspend")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !io.writable(ctx.read_only, "suspend") {
        return;
    }
    let r = ops::cronjob_suspend(
        &ctx.client,
        t.ns.as_deref().unwrap_or_default(),
        &t.name,
        !now,
    )
    .await;
    io.report(&r);
}

/// One-line progress text of a drain.
pub fn drain_progress(ev: &DrainEvent) -> String {
    match ev {
        DrainEvent::Cordoned => "drain: node cordoned".into(),
        DrainEvent::Planned { evict, skipped } => {
            format!("drain: evicting {evict} pod(s), skipping {skipped}")
        }
        DrainEvent::Skipped { pod, reason } => format!("drain: skipped {pod} ({reason})"),
        DrainEvent::Evicting(p) => format!("drain: evicting {p}"),
        DrainEvent::Retrying(p) => {
            format!("drain: {p} is protected by a PodDisruptionBudget; retrying")
        }
        DrainEvent::Evicted(p) => format!("drain: waiting for {p} to terminate"),
        DrainEvent::Gone(p) => format!("drain: {p} is gone"),
        DrainEvent::Failed { pod, error } => format!("drain: {pod} failed: {error}"),
        DrainEvent::Done => "drain: done".into(),
    }
}

async fn drain(ctx: &ViewCtx, io: &Io, t: &Target) {
    let form = InputDialog::new(
        format!("Drain node {}", t.name),
        vec![
            FieldSpec::new("ignore_daemonsets", "Ignore DaemonSets", FieldKind::Bool)
                .default_value("true"),
            FieldSpec::new(
                "delete_emptydir_data",
                "Delete emptyDir data",
                FieldKind::Bool,
            ),
            FieldSpec::new("force", "Force (unmanaged pods)", FieldKind::Bool),
            FieldSpec::new(
                "grace",
                "Grace period (s, blank = pod's)",
                FieldKind::Integer { min: Some(0) },
            ),
            FieldSpec::new(
                "timeout",
                "Timeout (s)",
                FieldKind::Integer { min: Some(1) },
            )
            .default_value("300")
            .required(),
        ],
    );
    let Some(v) = io.ask(form).await else { return };
    let opts = DrainOpts {
        ignore_daemonsets: v.field("ignore_daemonsets") == Some("true"),
        delete_emptydir_data: v.field("delete_emptydir_data") == Some("true"),
        force: v.field("force") == Some("true"),
        grace_period: v.field("grace").and_then(|s| s.parse().ok()),
        timeout: v
            .field("timeout")
            .and_then(|s| s.parse().ok())
            .map(Duration::from_secs),
        ..DrainOpts::default()
    };
    let d = TypeNameDialog::new(
        "Drain node",
        vec![format!("Evict every pod from node {}.", t.name)],
        t.name.clone(),
    );
    if io.ask(d).await.is_none() || !io.writable(ctx.read_only, "drain") {
        return;
    }
    run_drain(&ctx.client, io, &t.name, &opts).await;
}

/// Counts of a running drain, as its progress dialog shows them.
#[derive(Default)]
struct DrainStatus {
    planned: usize,
    evicted: usize,
    gone: usize,
    failed: usize,
    last: String,
}

impl DrainStatus {
    fn record(&mut self, ev: &DrainEvent) {
        match ev {
            DrainEvent::Planned { evict, .. } => self.planned = *evict,
            DrainEvent::Evicted(_) => self.evicted += 1,
            DrainEvent::Gone(_) => self.gone += 1,
            DrainEvent::Failed { .. } => self.failed += 1,
            _ => {}
        }
        self.last = drain_progress(ev);
    }

    fn lines(&self, cancelling: bool) -> Vec<String> {
        vec![
            format!(
                "{} to evict · {} accepted · {} gone · {} failed",
                self.planned, self.evicted, self.gone, self.failed
            ),
            if cancelling {
                "cancelling…".to_owned()
            } else {
                self.last.clone()
            },
        ]
    }
}

/// Drain `node` behind a progress dialog whose Esc cancels.
async fn run_drain(client: &Client, io: &Io, node: &str, opts: &DrainOpts) {
    let lines = ProgressLines::default();
    let dialog = ProgressDialog::new(format!("Draining node {node}"), lines.clone());
    let Some((token, mut dismissed)) = io.watch(dialog) else {
        return;
    };
    let cancel = CancellationToken::new();
    let (tx, mut rx) = unbounded_channel::<DrainEvent>();
    let mut status = DrainStatus::default();
    let run = ops::drain(client, node, opts, &cancel, Some(&tx));
    tokio::pin!(run);
    let result = loop {
        lines.set(status.lines(cancel.is_cancelled()));
        io.redraw();
        tokio::select! {
            r = &mut run => break r,
            Some(ev) = rx.recv() => {
                status.record(&ev);
                if matches!(ev, DrainEvent::Failed { .. }) {
                    io.error(drain_progress(&ev));
                }
            }
            // Esc, or the session changed.
            _ = &mut dismissed, if !cancel.is_cancelled() => {
                cancel.cancel();
                io.status(format!("cancelling the drain of {node}…"));
            }
        }
    };
    io.close(token);
    io.report(&result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_row_of_another_view_is_not_acted_on() {
        let (client, _handle) = k9rs_testkit::fake_api::mock_client();
        let ctx = ViewCtx {
            view_gvr: Gvr::new("k9rs.view", "2", "deployments"),
            gvr: Gvr::new("apps", "v1", "deployments"),
            descriptor: None,
            scope_ns: None,
            store: Arc::default(),
            discovery: Arc::new(Discovery::default()),
            access: Arc::new(AccessCache::new(client.clone())),
            client,
            read_only: false,
            singular: String::new(),
            short_names: Vec::new(),
            cluster: ClusterInfo::default(),
            plain: true,
            pod: None,
            exec: crate::shell::ExecEnv::default(),
            peers: Arc::from([]),
        };
        let row = |view: &str| ObjectKey::new(Gvr::new("k9rs.view", view, "pods"), None, "web");
        assert!(
            ctx.of_row(&row("1")).is_none(),
            "a pod name is no deployment"
        );
        let own = ObjectKey::new(ctx.view_gvr.clone(), None, "web");
        assert!(ctx.of_row(&own).is_some());
    }

    #[test]
    fn the_vim_preset_needs_two_gs_for_the_top() {
        let g = [Key::new(k9rs_core::KeyCode::Char('g'))];
        assert_eq!(
            table_keymap_for(Preset::Vim).lookup(&g),
            k9rs_tui::keymap::Lookup::Pending
        );
        assert!(matches!(
            table_keymap().lookup(&g),
            k9rs_tui::keymap::Lookup::Action(_)
        ));
    }

    #[test]
    fn every_action_key_parses_and_is_free_in_the_table_keymap() {
        let m = table_keymap();
        for a in ACTIONS {
            for k in a.default_keys {
                let key = single_key(k).unwrap_or_else(|| panic!("{} key {k}", a.id));
                // Keys the table keymap binds never reach the controller.
                assert_eq!(
                    m.lookup(&[key]),
                    k9rs_tui::keymap::Lookup::None,
                    "{} ({k}) is bound in the table keymap",
                    a.id
                );
            }
        }
        assert_eq!(
            single_key("shift-f"),
            Some(Key::new(k9rs_core::KeyCode::Char('F')))
        );
    }

    #[tokio::test]
    async fn a_session_reset_cancels_dialogs_of_older_flows() {
        let (ui, mut ui_rx) = unbounded_channel();
        let (act, _act_rx) = unbounded_channel();
        let io = Io::new(ui, act);
        let flow = io.for_flow();
        let waiting = tokio::spawn({
            let flow = flow.clone();
            async move { flow.ask(ConfirmDialog::new("t", vec![])).await }
        });
        assert!(matches!(ui_rx.recv().await, Some(UiCmd::Dialog { .. })));
        io.reset();
        assert_eq!(waiting.await.ok(), Some(None));
        // A late question from the old flow is not even shown.
        assert_eq!(flow.ask(ConfirmDialog::new("t", vec![])).await, None);
        assert!(ui_rx.try_recv().is_err());
    }

    #[test]
    fn containers_found_in_pods_workloads_and_cronjobs() {
        let pod = serde_json::json!({"spec":{"containers":[{"name":"a","image":"x:1"}]}});
        assert_eq!(containers_of(&pod), [("a".into(), "x:1".into())]);
        let dep = serde_json::json!({"spec":{"template":{"spec":{
            "initContainers":[{"name":"i","image":"b"}],"containers":[{"name":"m","image":"c"}]}}}});
        assert_eq!(
            containers_of(&dep),
            [("i".into(), "b".into()), ("m".into(), "c".into())]
        );
        let cj = serde_json::json!({"spec":{"jobTemplate":{"spec":{"template":{"spec":{
            "containers":[{"name":"j","image":"d"}]}}}}}});
        assert_eq!(containers_of(&cj), [("j".into(), "d".into())]);
    }

    #[test]
    fn type_name_rules() {
        assert!(needs_type_name(&Gvr::namespaces(), 1));
        assert!(needs_type_name(&Gvr::nodes(), 1));
        assert!(needs_type_name(&Gvr::pods(), 2));
        assert!(!needs_type_name(&Gvr::pods(), 1));
    }

    #[tokio::test]
    async fn dismissing_the_progress_dialog_cancels_the_drain() {
        use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client};
        let (client, handle) = mock_client();
        let _server = FakeServer::spawn(handle, |req| match req.path.as_str() {
            "/api/v1/pods" => Reply::list(
                vec![
                    serde_json::json!({"apiVersion": "v1", "kind": "Pod", "metadata": {
                    "name": "p", "namespace": "ns", "uid": "u",
                    "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet",
                        "name": "r", "uid": "r", "controller": true}]}}),
                ],
                "1",
            ),
            "/api/v1/nodes/n1" => Reply::ok(serde_json::json!(
                {"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1"}})),
            _ => Reply::status(429, "TooManyRequests", "disruption budget"),
        });
        let (ui, mut ui_rx) = unbounded_channel();
        let (act, mut act_rx) = unbounded_channel();
        let io = Io::new(ui, act);
        let opts = DrainOpts {
            timeout: None,
            retry_interval: Duration::from_millis(5),
            ..DrainOpts::default()
        };
        let flow = tokio::spawn({
            let io = io.for_flow();
            async move { run_drain(&client, &io, "n1", &opts).await }
        });
        let Some(UiCmd::Dialog { token, .. }) = ui_rx.recv().await else {
            panic!("no progress dialog");
        };
        io.answer(token, None);
        flow.await.expect("flow");
        assert!(
            std::iter::from_fn(|| ui_rx.try_recv().ok())
                .any(|c| matches!(c, UiCmd::CloseDialog(t) if t == token))
        );
        let report = std::iter::from_fn(|| act_rx.try_recv().ok())
            .filter_map(|a| match a {
                Action::Error(e) => Some(e),
                _ => None,
            })
            .last()
            .expect("report");
        assert!(
            report.contains("cancelled") && report.contains("ns/p"),
            "{report}"
        );
    }
}
