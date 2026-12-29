//! [`AppController`]: owns the cluster session and everything derived from it,
//! turns commands and selections into views, and feeds the TUI.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use k9rs_config::k9s::settings::Logger;
use k9rs_config::k9s::{Jump, K9sSettings};
use k9rs_core::json::fill_type_meta;
use k9rs_core::{
    Action, CellValue, ColumnSpec, ConnState, Delta, Gvr, Health, Key, KeyCode, ObjectKey,
    PackedObject, Related, Row, Scope, Timestamp,
};
use k9rs_kube::{
    AccessCache, ClusterSession, ConnectOptions, Discovery, DiscoveryWatcher, Kubeconfigs,
    MetricsClient, MetricsConfig, PermissionWatcher, fetch,
};
use k9rs_resources::DataSource;
use k9rs_resources::{Descriptor, Registry};
use k9rs_resources::{describe, redact, strip_managed_fields};
use k9rs_tui::chrome::{HeaderInfo, Rbac};
use k9rs_tui::{DialogValue, KeyHint, PickerDialog, Theme};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;

use crate::actions::{ActionService, Runtime, ViewCtx};
use crate::cluster;
use crate::command::{self, Command, NsArg, ResourceCmd};
use crate::config_errors::Problem;
use crate::drill::{self, Drill, RowFilter};
use crate::favorites::Favorites;
use crate::history::{History, Location, ObjectView, Target};
use crate::hotkeys::Hotkeys;
use crate::keys::Press;
use crate::kubeconfig_watch::KubeconfigWatcher;
use crate::live::{Store, StoreKey, TaskGuard};
use crate::logs::{self, LogSession};
use crate::msg::{CtlMsg, Intent, UiCmd, ViewId};
use crate::multi::Namespaces;
use crate::nsstate;
use crate::palette::Recent;
use crate::pf::{self, PfSession};
use crate::secret;
use crate::shell::{ExecEnv, ExecSettings};
use crate::theme_setup::ThemeSource;
use crate::user_config;
use k9rs_tui::Selection;

mod configured;
mod connect;
mod explain;
mod extras;
mod fetches;
mod gaps;
mod panels;
mod panes;
mod pins;
mod reapply;
mod recall;
mod related;
mod rename;
mod used_by;
use extras::Extra;
mod settings;
mod version;
pub use settings::ConfigSource;
pub(crate) mod nav;

/// Read-only switch that every mutating action checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppState {
    /// Refuse every mutating action (`--readonly`, `k9s.readOnly`).
    pub read_only: bool,
}

/// Static configuration of a controller.
#[derive(Clone)]
pub struct ControllerConfig {
    /// Loaded kubeconfigs.
    pub kubeconfigs: Arc<Kubeconfigs>,
    /// `--context`.
    pub context: Option<String>,
    /// `-n` / `-A`.
    pub namespace: Option<NsArg>,
    /// View to open first (`-c`, `default_view`), default `pods`.
    pub initial_command: String,
    /// Mutation guard (`--readonly` or the global `readOnly`).
    pub state: AppState,
    /// `--readonly`: applies whatever the context says.
    pub cli_read_only: bool,
    /// Let `:readonly off` override a context's `readOnly: true`.
    pub allow_read_only_override: bool,
    /// Problems in the configuration files (`:warnings`).
    pub problems: Vec<Problem>,
    /// `state.yaml` location (namespace persistence); `None` disables.
    pub state_path: Option<PathBuf>,
    /// Discovery cache directory; `None` disables the on-disk cache.
    pub cache_dir: Option<PathBuf>,
    /// User aliases (`aliases.yaml`): alias → resource.
    pub aliases: BTreeMap<String, String>,
    /// Descriptors.
    pub registry: Registry,
    /// Metrics poll interval.
    pub metrics_interval: std::time::Duration,
    /// The kubeconfig files `config.yaml` or the command line name (empty:
    /// the environment's).
    pub kubeconfig_files: Vec<String>,
    /// Connection timeout.
    pub connect: ConnectOptions,
    /// `logger:` settings (tail, buffer, window, wrapping, …).
    pub logger: Logger,
    /// The `k9rs.logs:` section.
    pub logs: k9rs_config::k9rs::LogsSection,
    /// `k9rs.sparklines`: pod tables draw a CPU sparkline.
    pub sparklines: bool,
    /// `k9rs.restore_tabs`: remember tabs and panes per context.
    pub restore_tabs: bool,
    /// Frame rate, mouse and Ctrl-C of the configuration.
    pub options: k9rs_tui::LiveOptions,
    /// Hands changed `options` to the running application.
    pub tuner: Option<k9rs_tui::Tuner>,
    /// Theme handed to views the controller builds itself (logs).
    pub theme: Theme,
    /// Shell and port-forward settings.
    pub exec: Arc<ExecSettings>,
    /// Config directory (per-context settings); `None` disables.
    pub config_dir: Option<PathBuf>,
    /// Picks the skin again after a `:ctx` switch; `None` keeps [`Self::theme`].
    pub themes: Option<ThemeSource>,
    /// Named mixed-kind views (`k9rs.views`).
    pub views: BTreeMap<String, Vec<String>>,
    /// Filter applied when a kind is opened (`k9rs.default_filters`).
    pub default_filters: BTreeMap<String, String>,
    /// `hotkeys.yaml`, for the help view.
    pub hotkeys: Arc<Hotkeys>,
    /// `jumps.yaml`, by source `group/version/resource`.
    pub jumps: BTreeMap<String, Jump>,
    /// `k9rs.sync_kubectl_context`.
    pub sync_kubectl_context: bool,
    /// `views.yaml` sort columns.
    pub sorts: BTreeMap<Gvr, user_config::Sort>,
    /// What is wrong with the key bindings; they are read once, at startup.
    pub key_problems: Vec<Problem>,
    /// Problems of the companion files, part of `:warnings` with [`Self::problems`].
    pub user_problems: Vec<Problem>,
    /// Read the companion files again on each connect, with the context's own.
    pub reload_user_files: bool,
    /// The effective `k9s:` settings.
    pub settings: K9sSettings,
    /// Where the settings came from, to read them again.
    pub source: Option<ConfigSource>,
    /// [`Self::initial_command`] was asked for (`-c`, `defaultView`): it wins
    /// over the view last open.
    pub initial_explicit: bool,
}

impl ControllerConfig {
    /// Defaults around a set of kubeconfigs.
    pub fn new(kubeconfigs: Kubeconfigs) -> Self {
        Self {
            kubeconfigs: Arc::new(kubeconfigs),
            context: None,
            namespace: None,
            initial_command: "pods".into(),
            state: AppState::default(),
            cli_read_only: false,
            allow_read_only_override: false,
            problems: Vec::new(),
            state_path: None,
            cache_dir: None,
            aliases: BTreeMap::new(),
            registry: Registry::builtin(),
            metrics_interval: std::time::Duration::from_secs(10),
            kubeconfig_files: Vec::new(),
            connect: ConnectOptions::default(),
            logger: Logger::default(),
            logs: k9rs_config::k9rs::LogsSection::default(),
            sparklines: false,
            restore_tabs: false,
            options: k9rs_tui::LiveOptions::default(),
            tuner: None,
            theme: Theme::default(),
            exec: Arc::default(),
            config_dir: None,
            themes: None,
            views: BTreeMap::new(),
            default_filters: BTreeMap::new(),
            hotkeys: Arc::default(),
            key_problems: Vec::new(),
            jumps: BTreeMap::new(),
            sync_kubectl_context: false,
            sorts: BTreeMap::new(),
            user_problems: Vec::new(),
            reload_user_files: false,
            settings: K9sSettings::default(),
            source: None,
            initial_explicit: false,
        }
    }
}

struct Live {
    session: ClusterSession,
    discovery: Arc<Discovery>,
    metrics: MetricsClient,
    access: Arc<AccessCache>,
    permissions: Option<PermissionWatcher>,
    context: String,
    cluster: String,
    watcher: Option<DiscoveryWatcher>,
    forwards: PfSession,
    /// Server `Table` lists, shared between views.
    tables: Arc<crate::cluster::TableCache>,
    /// Namespace names as last listed, for the palette.
    namespaces: nav::NamespaceCache,
    /// Requests that got no credentials.
    auth: Option<watch::Receiver<u64>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Special {
    None,
    Contexts,
    Aliases,
    Helm,
    Forwards,
    Help,
    Warnings,
    History,
    Mixed,
    /// The events of one object.
    Events,
    /// What uses one object (`u`).
    UsedBy,
}

enum ViewKind {
    Table,
    Detail,
    Log,
    Tree,
    /// `:pulses` and `:capacity`: a view fed by its own task.
    Panel,
}

struct ViewState {
    /// What the UI calls this view (0 until [`AppController::push_view`]).
    id: ViewId,
    kind: ViewKind,
    /// The unique GVR of the TUI view.
    view_gvr: Gvr,
    /// Namespace of the watch scope (`None` = all namespaces or cluster scope).
    scope_ns: Option<String>,
    special: Special,
    /// The real resource (for tables).
    gvr: Gvr,
    /// Container views: the pod they show.
    containers_of: Option<(String, String)>,
    /// The store holds metadata only: opening a row fetches the object.
    partial: bool,
    store: Arc<Mutex<Store>>,
    /// Detail views: what is shown (re-rendered by `m` and `x`).
    detail: Option<Detail>,
    /// Secret detail views: show decoded `data` values.
    decoded: bool,
    /// Log views: the stream (dropped, and so stopped, with the view).
    log: Option<LogSession>,
    /// Helm and diff state.
    extra: Extra,
    /// Keeps the view's table up to date; aborted with the view.
    task: Option<TaskGuard>,
    /// How to start `task` again (plain tables).
    opened: Option<reapply::Opened>,
    /// The history entry this view is, if it can be returned to.
    loc: Option<Location>,
    /// The `:history` view: the places its rows stand for.
    listed: Vec<Location>,
    /// Mixed views: the kinds and their objects.
    mixed: nav::MixedStores,
    /// Views of several kinds: what RBAC lets them show.
    limits: Option<gaps::Limits>,
}

/// The content of a YAML or describe view.
struct Detail {
    obj: Value,
    intent: Intent,
    /// Describe: the events and other objects shown along with it.
    related: Related,
}

/// The row something is shown of.
struct RowRef {
    gvr: Gvr,
    namespace: Option<String>,
    name: String,
    /// The row's key as the table shows it (`ns/name`).
    key: String,
    /// The row is a container of a pod.
    in_containers: bool,
}

/// An open "which container?" dialog for `l` / `p`.
struct ContainerPick {
    token: u64,
    /// The view the question was asked from.
    view: Option<ViewId>,
    gvr: Gvr,
    pod: Arc<Value>,
    containers: Vec<String>,
    previous: bool,
}

/// The first item of the container picker.
pub const ALL_CONTAINERS: &str = "all containers";

/// How long the on-disk discovery cache of a context is trusted.
const DISCOVERY_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// Dialog tokens of the controller itself start here, far from the actions'.
const PICKER_TOKENS: u64 = 1 << 63;

/// The unique GVR a TUI view listens on, so two views of the same kind never
/// see each other's deltas.
pub fn view_gvr(id: u64, real: &Gvr) -> Gvr {
    Gvr::new("k9rs.view", id.to_string(), real.resource.clone())
}

/// See the module docs.
pub struct AppController {
    cfg: ControllerConfig,
    ui: UnboundedSender<UiCmd>,
    actions: UnboundedSender<Action>,
    live: Option<Live>,
    views: Vec<ViewState>,
    /// Tabs and panes; `views`, `namespace`, `multi` and `histories` are
    /// those of one of them.
    panes: panes::Panes,
    /// The active namespace; all namespaces while [`Self::multi`] is set.
    namespace: Scope,
    /// Two or more selected namespaces, else empty.
    multi: Vec<String>,
    /// Back/forward history per context.
    histories: HashMap<String, History>,
    /// Filter and cursor for the table about to be reopened from history.
    restore: Option<(String, Option<StoreKey>)>,
    /// The open command palette.
    palette: Option<nav::OpenPalette>,
    /// Palette entries used recently.
    recent: Recent,
    next_id: u64,
    /// Requests to the API server in flight for views.
    fetches: fetches::Fetches,
    /// The context being connected to.
    connecting: Option<connect::Arrival>,
    /// API groups that changed and have not been discovered again yet.
    stale_groups: std::collections::BTreeSet<String>,
    /// The identity of the next view pushed.
    next_view: ViewId,
    /// The view just dropped to open another in its place.
    replacing: Option<ViewId>,
    show_managed: bool,
    /// The `EV` column as last toggled; `None` follows `ui.eventMarkers`.
    event_marks: Option<bool>,
    /// Favourite namespaces of the connected context.
    favorites: Favorites,
    /// How each table view (by view GVR) restricts its rows, to reopen it in
    /// another namespace.
    filters: HashMap<Gvr, RowFilter>,
    pick: Option<ContainerPick>,
    /// The log pipe's dialog and results.
    pipe: panels::PipeState,
    /// The `:diff` in progress.
    compare: extras::CompareState,
    /// The next view opened after an access review takes the top one's place.
    replacing_next: bool,
    /// The command line to record in the history once its view is open.
    rerun: Option<String>,
    /// A line typed while connecting, run once its pane has opened.
    typed_next: Option<(k9rs_tui::PaneId, String)>,
    /// The kubeconfig changed while credentials were being reloaded.
    reload_again: bool,
    /// Mutation guard.
    pub state: AppState,
    /// Runs actions and plugins.
    svc: ActionService,
    /// Configuration problems, including ones found after startup.
    problems: Vec<Problem>,
    /// `readOnly` of the connected context.
    context_read_only: Option<bool>,
    /// Token of the open "turn read-only off?" dialog.
    read_only_confirm: Option<u64>,
    /// The next table shows less than asked for, because of RBAC.
    restriction: Option<nav::Restriction>,
    /// What RBAC allowed when each table was opened, by view GVR.
    restrictions: std::collections::HashMap<Gvr, nav::Restriction>,
    /// Watches the kubeconfig files.
    kubeconfig_watcher: Option<KubeconfigWatcher>,
    /// The first view has been opened once.
    started: bool,
    /// `view.active` of the connected context's config file.
    context_view: String,
    /// `logo` of the connected context's config file.
    context_logo: String,
    /// Watches the config files (`ui.reactive`).
    config_watcher: Option<KubeconfigWatcher>,
    /// Where the file watchers report, to start them again on new files.
    watch_tx: Option<tokio::sync::mpsc::UnboundedSender<CtlMsg>>,
    /// Read-only mode as the `:xray` footers see it.
    /// Refreshes the open YAML or describe view (`liveViewAutoRefresh`).
    live_refresh: Option<tokio::time::Interval>,
    /// When credentials were last re-requested.
    last_reauth: Option<std::time::Instant>,
    /// Which objects have a port-forward; outlives sessions.
    marks: watch::Sender<Arc<pf::Marks>>,
}

fn kind_label(g: &Gvr) -> String {
    g.resource.clone()
}

impl AppController {
    /// A controller that is not connected yet; send [`CtlMsg::Start`] or call
    /// [`AppController::attach`].
    pub fn new(
        cfg: ControllerConfig,
        ui: UnboundedSender<UiCmd>,
        actions: UnboundedSender<Action>,
    ) -> Self {
        let namespace = match &cfg.namespace {
            Some(NsArg::Named(n)) => Scope::Namespace(n.clone()),
            _ => Scope::AllNamespaces,
        };
        let multi = match &cfg.namespace {
            Some(NsArg::Many(v)) => v.clone(),
            _ => Vec::new(),
        };
        let state = AppState {
            read_only: cfg.state.read_only || cfg.cli_read_only,
        };
        let problems = [cfg.problems.clone(), cfg.user_problems.clone()].concat();
        let svc = ActionService::new(ui.clone(), actions.clone(), Runtime::default());
        svc.read_only_gate()
            .store(state.read_only, std::sync::atomic::Ordering::SeqCst);
        Self {
            cfg,
            ui,
            actions,
            live: None,
            views: Vec::new(),
            panes: panes::Panes::default(),
            namespace,
            multi,
            histories: HashMap::new(),
            restore: None,
            palette: None,
            recent: Recent::default(),
            next_id: 1,
            next_view: 1,
            fetches: fetches::Fetches::default(),
            connecting: None,
            stale_groups: std::collections::BTreeSet::new(),
            replacing: None,
            show_managed: false,
            event_marks: None,
            favorites: Favorites::default(),
            filters: HashMap::new(),
            pick: None,
            pipe: panels::PipeState::default(),
            compare: extras::CompareState::default(),
            state,
            svc,
            problems,
            context_read_only: None,
            read_only_confirm: None,
            restriction: None,
            restrictions: std::collections::HashMap::new(),
            replacing_next: false,
            rerun: None,
            typed_next: None,
            reload_again: false,
            kubeconfig_watcher: None,
            last_reauth: None,
            started: false,
            context_view: String::new(),
            context_logo: String::new(),
            config_watcher: None,
            watch_tx: None,
            live_refresh: None,
            marks: watch::Sender::new(Arc::default()),
        }
    }

    /// Give actions access to the terminal, plugins and the editor.
    pub fn set_runtime(&mut self, rt: Runtime) {
        self.svc.set_runtime(rt);
    }

    fn ui(&self, c: UiCmd) {
        let _ = self.ui.send(c);
        let _ = self.actions.send(Action::Render);
    }

    fn act(&self, a: Action) {
        let _ = self.actions.send(a);
    }

    fn err(&self, msg: impl Into<String>) {
        self.act(Action::Error(msg.into()));
    }

    /// Process messages until the channel closes.
    pub async fn run(mut self, mut rx: UnboundedReceiver<CtlMsg>) {
        loop {
            let (watcher, auth, permissions) = match self.live.as_mut() {
                Some(l) => (l.watcher.as_mut(), l.auth.as_mut(), l.permissions.as_mut()),
                None => (None, None, None),
            };
            let permitted = async {
                if let Some(p) = permissions
                    && p.changed().await
                {
                    return;
                }
                std::future::pending::<()>().await;
            };
            let changed = async {
                match watcher {
                    Some(w) => w.rx.recv().await,
                    None => std::future::pending().await,
                }
            };
            let auth_failed = async {
                if let Some(rx) = auth
                    && rx.changed().await.is_ok()
                {
                    return;
                }
                std::future::pending::<()>().await;
            };
            let live_refresh = &mut self.live_refresh;
            let refresh = async {
                match live_refresh {
                    Some(i) => {
                        i.tick().await;
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = refresh => self.refresh_live_detail(),
                () = auth_failed => self.reauthenticate(),
                () = permitted => self.on_permissions_changed(),
                m = rx.recv() => match m {
                    Some(m) => self.apply(m).await,
                    None => break,
                },
                Some(ch) = changed => self.on_discovery_changed(ch.0),
                Some(f) = self.fetches.rx.recv() => {
                    self.deliver(f).await;
                    self.save_tabs();
                }
                Some(done) = self.pipe.done.1.recv() => self.pipe_finished(done),
                Some(done) = self.compare.done.1.recv() => self.compared(done),
            }
        }
    }

    /// Handle one message, and wait for what it asks of the server.
    /// [`Self::run`] does not wait.
    pub async fn handle(&mut self, msg: CtlMsg) {
        self.apply(msg).await;
        self.settle().await;
        self.save_tabs();
    }

    async fn apply(&mut self, msg: CtlMsg) {
        self.dispatch(msg).await;
        self.flush_replacing();
        self.save_tabs();
    }

    async fn dispatch(&mut self, msg: CtlMsg) {
        match msg {
            CtlMsg::Layout { layout, open } => self.apply_layout(layout, open),
            CtlMsg::Start => {
                // First, so that connection errors are not overwritten.
                self.flash_problems();
                self.start();
            }
            CtlMsg::KubeconfigChanged => self.reload_kubeconfigs(),
            CtlMsg::ConfigChanged => self.reload_config(),
            CtlMsg::Command(c) => {
                self.recent.used(crate::palette::Run::Command(c.clone()));
                self.command(&c);
                self.remember_view(&c);
            }
            CtlMsg::Hotkey {
                command,
                keep_history,
            } => self.run_hotkey(&command, keep_history),
            CtlMsg::Select { key, intent } => self.select(&key, intent).await,
            CtlMsg::Closed(views) => self.views_closed(&views),
            CtlMsg::On { view, msg } => self.on_view(view, *msg).await,
            CtlMsg::Snapshot { filter, selected } => {
                if let Some(view) = self.top_id() {
                    self.snapshot(view, filter, selected);
                }
            }
            CtlMsg::Back => self.history_back(),
            CtlMsg::Forward => self.history_forward(),
            CtlMsg::Palette { hints } => self.open_palette(&hints),
            CtlMsg::SaveFilter(text) => self.save_filter(&text),
            CtlMsg::HideCompleted { resource, hide } => self.save_hide_completed(resource, hide),
            CtlMsg::SaveColumns { resource, layout } => self.save_columns(resource, layout),
            CtlMsg::Namespaces(names) => self.pick_namespaces(names),
            CtlMsg::Node(key) => self.open_node(key).await,
            CtlMsg::ToggleDiff => self.toggle_diff(),
            CtlMsg::Explain(row) => self.explain_view(row.as_deref()),
            CtlMsg::ToggleValues => self.toggle_values(),
            CtlMsg::Key { press, selection } => self.key(press, selection).await,
            CtlMsg::LastView => self.history_last(),
            CtlMsg::PinnedContext(slot) => self.switch_pinned(slot),
            CtlMsg::Dialog { token, value } => {
                if let Some(p) = self.palette.take_if(|p| p.token == token) {
                    self.palette_answer(p, value);
                } else if let Some(pick) = self.pick.take_if(|p| p.token == token) {
                    self.picked(pick, value).await;
                } else if self.read_only_confirm.take_if(|t| *t == token).is_some() {
                    if value == Some(DialogValue::Confirmed) {
                        self.set_read_only(false);
                    }
                } else if self.compare.owns(token) {
                    self.cancel_compare();
                } else if self.pipe.owns(token) {
                    self.pipe_answered(value);
                } else {
                    self.svc.answer(token, value);
                }
            }
            CtlMsg::CancelAction => self.svc.reset(),
            CtlMsg::ToggleManaged => {
                if let Some(Extra::LastApplied(diff)) = self.views.last().map(|v| &v.extra) {
                    diff.toggle_owners();
                    return;
                }
                self.show_managed = !self.show_managed;
                self.clear_diff();
                self.refresh_detail();
            }
            CtlMsg::ToggleDecode => {
                let Some(top) = self.views.last_mut() else {
                    return;
                };
                // A description never shows values: there is nothing to decode.
                let yaml = top
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.intent == Intent::Yaml);
                if yaml && secret::is_secret(&top.gvr) {
                    top.decoded = !top.decoded;
                    self.clear_diff();
                    self.refresh_detail();
                } else {
                    self.act(Action::Status("x decodes secrets only".into()));
                }
            }
            CtlMsg::LogWindow(w) => self.restart_logs(w),
            CtlMsg::Warp(namespace) => self.warp(namespace),
        }
    }

    /// A message about `view`. The user may have been looking at a view that
    /// has since been covered, replaced or closed.
    async fn on_view(&mut self, view: ViewId, msg: CtlMsg) {
        if let CtlMsg::Snapshot { filter, selected } = msg {
            self.snapshot(view, filter, selected);
        } else if self.top_id() == Some(view) {
            Box::pin(self.dispatch(msg)).await;
        } else {
            tracing::debug!(?msg, view, "dropped: its view is not on top");
        }
    }

    /// A key the views did not bind. A press with no built-in action left on
    /// it only reaches plugins.
    async fn key(&mut self, press: Press, selection: Selection) {
        let key = press.key;
        if press.builtin && self.extra_key(&press, &selection) {
            return;
        }
        if self
            .views
            .last()
            .is_some_and(|v| v.special == Special::Contexts)
            && key == Key::new(KeyCode::Char('r'))
            && press.allows("context.rename")
        {
            if let Some(row) = selection.key {
                self.rename_context(row.name);
            }
            return;
        }
        if matches!(self.views.last().map(|v| &v.kind), Some(ViewKind::Tree)) {
            self.node_key(press, selection);
            return;
        }
        if let (Some(live), Some(Special::Forwards)) =
            (&self.live, self.views.last().map(|v| v.special))
        {
            if press.allows("delete") {
                let forwards = live.forwards.forwards();
                let (io, _) = self.svc.flow();
                tokio::spawn(async move {
                    pf::view_key(forwards, &io, key, &selection).await;
                });
            }
        } else if let Some(ctx) = self.view_ctx() {
            let namespace = if press.builtin {
                self.namespace_key(&ctx, key, &selection)
            } else {
                None
            };
            match namespace {
                Some(ns) => self.set_namespace(ns),
                None => self.svc.on_key(ctx, press, selection),
            }
        }
    }

    // ------------------------------------------------------------ connecting

    /// Open what a context starts with; `true` when that was its saved tabs.
    fn open_initial(&mut self) -> bool {
        // As k9s: `-c` wins the first time, then each context returns to the
        // view it was left in.
        let asked = !std::mem::replace(&mut self.started, true) && self.cfg.initial_explicit;
        if !asked && self.restore_tabs() {
            return true;
        }
        let first = (!asked)
            .then(|| self.last_view())
            .flatten()
            .unwrap_or_else(|| self.cfg.initial_command.clone());
        self.command(&first);
        if self.views.is_empty() && !self.opening() {
            self.command("pods");
        }
        false
    }

    /// Use an existing session (tests pass a mock client). Runs discovery.
    pub async fn attach(&mut self, session: ClusterSession, watch: bool) -> Result<(), String> {
        let discovery = connect::discover(&session, self.cfg.cache_dir.clone()).await?;
        self.install(session, discovery, watch);
        Ok(())
    }

    /// Make `session`, whose kinds are `discovery`, the one in use.
    fn install(&mut self, session: ClusterSession, discovery: Discovery, watch: bool) {
        let client = session.client().clone();
        let context = session.context_name().unwrap_or("default").to_owned();
        let key = self
            .cfg
            .kubeconfigs
            .context(&context)
            .map_or_else(|| context.clone(), |c| c.cluster);
        let watcher = watch.then(|| Discovery::watch_changes(session.reflectors()));
        let metrics = MetricsClient::new(
            client.clone(),
            MetricsConfig {
                interval: self.cfg.metrics_interval,
            },
        );
        let client_for_forwards = client.clone();
        let access = Arc::new(AccessCache::new(client));
        let permissions = watch.then(|| {
            k9rs_kube::watch_permissions(
                session.reflectors(),
                access.clone(),
                k9rs_kube::rbac::UNWATCHED_TTL,
            )
        });
        // Active namespace: CLI > persisted > context default.
        if self.cfg.namespace.is_none() {
            let ns = self
                .persisted_namespace(&key, &context)
                .unwrap_or_else(|| Scope::Namespace(session.default_namespace().to_owned()).into());
            self.set_active(ns);
        }
        let saved = self
            .cfg
            .exec
            .forwards_path
            .clone()
            .map(|path| pf::Saved::new(path, self.state_key(&key, &context)));
        let forwards = PfSession::new(
            client_for_forwards,
            saved,
            self.marks.clone(),
            self.actions.clone(),
        );
        if self.cfg.exec.restore_port_forwards {
            self.restore_forwards(forwards.forwards());
        }
        let loaded =
            self.cfg.config_dir.as_deref().map(|d| {
                k9rs_config::load_context_config(d, &key, &context).map_err(|e| e.summary())
            });
        let (context_config, context_read_only) = match loaded {
            Some(Ok(c)) => {
                let read_only = c.as_ref().and_then(|c| c.read_only);
                (c, read_only)
            }
            // Do not guess that an unreadable file allows changes.
            Some(Err(e)) => {
                self.err(format!("context config, staying read-only: {e}"));
                (None, Some(true))
            }
            None => (None, None),
        };
        let context_config = context_config.unwrap_or_default();
        self.context_view = context_config.view.active;
        self.context_logo = context_config.logo;
        let configured = context_config.namespace;
        self.load_user_files(&key, &context);
        self.favorites = Favorites::open(
            self.cfg.state_path.as_deref(),
            self.state_key(&key, &context),
            configured.favorites,
            configured.lock_favorites,
        );
        if let Scope::Namespace(n) = &self.namespace {
            self.favorites.visit(n);
        }
        let auth = session.auth_failures();
        self.live = Some(Live {
            tables: Arc::default(),
            auth,
            forwards,
            session,
            discovery: Arc::new(discovery),
            metrics,
            access,
            permissions,
            context,
            cluster: key,
            watcher,
            namespaces: nav::NamespaceCache::default(),
        });
        self.metrics_fallback(&Scope::AllNamespaces.into());
        self.apply_context_read_only(context_read_only);
        self.send_prefs();
        self.refresh_namespaces();
        self.send_completions();
        self.act(Action::ConnState(ConnState::Live));
        self.send_header(Rbac::Unknown);
        self.report_partial_discovery();
        self.warn_unsupported_version();
    }

    fn restore_forwards(&self, forwards: pf::Forwards) {
        let actions = self.actions.clone();
        tokio::spawn(async move {
            let (ok, failed) = forwards.restore().await;
            if !failed.is_empty() {
                let _ = actions.send(Action::Error(format!(
                    "cannot restore port-forward {}",
                    failed.join("; ")
                )));
            } else if ok > 0 {
                let _ = actions.send(Action::Status(format!("restored {ok} port-forward(s)")));
            }
        });
    }

    /// `attempted`: the context that could not be reached (`None`: the kubeconfig default).
    fn connect_failed(&mut self, attempted: Option<&str>, error: &str) {
        self.act(Action::ConnState(ConnState::Failed(error.to_owned())));
        self.err(format!("cannot connect: {error}"));
        self.live = None;
        self.reset_views();
        self.collapse_panes();
        // The header keeps saying where we tried to go, not "-".
        let ctx = attempted
            .map(str::to_owned)
            .or_else(|| self.cfg.kubeconfigs.current_context().map(str::to_owned))
            .unwrap_or_default();
        let info = self.cfg.kubeconfigs.context(&ctx);
        self.ui(UiCmd::Header(HeaderInfo {
            cluster: info.as_ref().map(|c| c.cluster.clone()).unwrap_or_default(),
            namespace: info
                .and_then(|c| c.namespace)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| self.ns_label()),
            context: ctx,
            ..HeaderInfo::default()
        }));
        self.push_contexts();
    }

    fn state_key(&self, cluster: &str, context: &str) -> String {
        format!("{cluster}/{context}")
    }

    fn persisted_namespace(&self, cluster: &str, context: &str) -> Option<Namespaces> {
        let path = self.cfg.state_path.as_ref()?;
        nsstate::load(path, cluster, context).map(|ns| NsArg::parse(&ns).into())
    }

    fn persist_namespace(&self) {
        let (Some(path), Some(live)) = (&self.cfg.state_path, &self.live) else {
            return;
        };
        if let Err(e) = nsstate::save(path, &live.cluster, &live.context, self.ns_label()) {
            tracing::warn!(error = %e, "cannot persist namespace");
        }
    }

    fn ns_label(&self) -> String {
        self.active().label()
    }

    fn header(&self) -> HeaderInfo {
        match &self.live {
            Some(l) => HeaderInfo {
                context: l.context.clone(),
                cluster: l.cluster.clone(),
                k8s_version: l
                    .session
                    .server_version()
                    .map(|v| v.git_version.clone())
                    .unwrap_or_default(),
                namespace: self.ns_label(),
                rbac: Rbac::Unknown,
                favorites: self.favorites.keys(),
                read_only: self.state.read_only,
            },
            None => HeaderInfo::default(),
        }
    }

    fn send_header(&self, rbac: Rbac) {
        let mut h = self.header();
        h.rbac = rbac;
        self.ui(UiCmd::Header(h));
    }

    /// Check `list` on the top table's resource in the background and update the
    /// badge. Several namespaces are asked about one by one.
    fn check_rbac(&self, gvr: &Gvr, listed: &Namespaces) {
        let Some(l) = &self.live else { return };
        let access = l.access.clone();
        let (gvr, scopes) = (gvr.clone(), listed.scopes());
        let (ui, actions) = (self.ui.clone(), self.actions.clone());
        tokio::spawn(async move {
            let mut ok = true;
            for scope in &scopes {
                let ns = match scope {
                    Scope::Namespace(n) => Some(n.as_str()),
                    _ => None,
                };
                ok &= access.can_i("list", &gvr, ns).await;
            }
            let _ = ui.send(UiCmd::Rbac(if ok { Rbac::Allowed } else { Rbac::Denied }));
            let _ = actions.send(Action::Render);
        });
    }

    fn send_completions(&self) {
        let Some(l) = &self.live else { return };
        let mut words: Vec<String> = l
            .discovery
            .iter()
            .flat_map(|(g, i)| {
                std::iter::once(g.resource.clone()).chain(i.short_names.iter().cloned())
            })
            .chain(self.cfg.aliases.keys().cloned())
            .chain(
                command::COMMANDS
                    .iter()
                    .filter(|c| c.everywhere)
                    .map(|c| c.name().to_owned()),
            )
            .chain(self.view_names())
            .collect();
        words.sort();
        words.dedup();
        self.ui(UiCmd::Completions(words));
    }

    // -------------------------------------------------------------- commands

    fn command(&mut self, line: &str) {
        let expanded = match command::expand_aliases(line, &self.cfg.aliases) {
            Ok(expanded) => expanded,
            Err(e) => return self.err(e),
        };
        let Some(cmd) = command::parse(&expanded) else {
            return;
        };
        // A resource typed while a context is still being reached (`:ctx prod`,
        // then `:deploy` at once) waits for it, and is expanded with its
        // aliases then. It once said "not connected" and was lost.
        if let Command::Resource(r) = &cmd
            && r.context.is_none()
            && self.live.is_none()
            && let Some(arrival) = &mut self.connecting
        {
            arrival.typed = Some(line.to_owned());
            let status = format!(":{} opens once connected", line.trim());
            return self.act(Action::Status(status));
        }
        // Views without their own history target are reopened by their command.
        let depth = self.views.len();
        self.rerun = (cmd.opens() == command::Opens::Rerun).then(|| line.to_owned());
        match cmd {
            Command::Quit => self.act(Action::Quit),
            Command::Layout { op, then } => self.ui(UiCmd::Layout { op, then }),
            Command::Warnings => self.push_warnings(),
            Command::ReadOnly(arg) => self.read_only_command(arg),
            Command::Help => self.push_help(),
            Command::Aliases => self.push_aliases(),
            Command::PortForwards => self.push_forwards(),
            Command::Pulses(ns) => self.open_pulses(ns),
            Command::Capacity(ns) => self.open_capacity(ns),
            Command::Pipe => self.ask_pipe(),
            Command::Jaq => self.ask_jaq(),
            Command::AllContainers => self.toggle_all_containers(),
            Command::Logs(logs) => self.open_matching_logs(logs),
            Command::Crd => {
                self.open_alias("customresourcedefinitions", None, None, None, None);
            }
            Command::Ctx(None) => self.push_contexts(),
            Command::Ctx(Some(name)) => self.switch_context(&name, None),
            Command::Pin(name) => self.pin_context(name),
            Command::Unpin(name) => self.unpin_context(name),
            Command::Ns(None) => {
                self.open_alias("namespaces", None, None, None, None);
            }
            Command::Ns(Some(ns)) => self.set_namespace(ns),
            Command::Resource(r) => self.resource_command(r),
            Command::Xray { kind, namespace } => self.open_xray(&kind, namespace),
            Command::Diff(d) => self.open_diff(d),
            Command::Explain(target) => self.explain_command(target.as_deref()),
            Command::History => self.push_history(),
            Command::Workflow { verb, args } => self.workflow(verb, &args),
            Command::Invalid(usage) => self.err(usage),
        }
        // Unless the view waits for an access review, which then records it.
        if let Some(line) = self.rerun.take()
            && self.views.len() > depth
        {
            let scope = self.active();
            self.record(Target::Command(line), scope);
        }
    }

    /// `:create`, `:apply`, `:cp`.
    fn workflow(&mut self, verb: &str, args: &str) {
        let Some(live) = &self.live else {
            return self.err("not connected");
        };
        let namespace = match self.active() {
            Namespaces::One(Scope::Namespace(n)) => n,
            _ => live.session.default_namespace().to_owned(),
        };
        let current = self.view_ctx().filter(|c| c.plain).map(|c| c.gvr);
        let env = crate::create::CmdEnv {
            client: live.session.client().clone(),
            discovery: live.discovery.clone(),
            access: live.access.clone(),
            read_only: self.state.read_only,
            namespace,
            current,
            context: live.context.clone(),
        };
        let (io, rt) = self.svc.flow();
        crate::create::command(env, rt, io, verb, args);
    }

    fn resource_command(&mut self, r: ResourceCmd) {
        if let Some(ctx) = r.context.clone() {
            let mut again = r;
            again.context = None;
            self.switch_context(&ctx, Some(again));
            return;
        }
        self.open_resource_cmd(r);
    }

    fn open_resource_cmd(&mut self, r: ResourceCmd) {
        if crate::helm_view::is_helm_alias(&r.resource) {
            self.open_helm(r);
            return;
        }
        let ns = r.namespace.clone();
        if self.open_kinds(&r.resource, ns.clone(), r.filter.clone()) {
            return;
        }
        let filter = match r.fields.clone() {
            Some(fields) => RowFilter::Selectors {
                labels: r.selector.clone().unwrap_or_default(),
                fields,
            },
            None => r
                .selector
                .clone()
                .map_or(RowFilter::None, RowFilter::Labels),
        };
        self.open_alias(&r.resource, ns, Some(filter), None, r.filter.clone());
    }

    fn resolve(&self, input: &str) -> Option<Gvr> {
        let live = self.live.as_ref()?;
        let expanded = command::expand_aliases(input, &self.cfg.aliases).ok()?;
        expanded
            .split_whitespace()
            .next()
            .and_then(|target| live.discovery.resolve(target))
            .or_else(|| live.discovery.resolve(input))
    }

    fn open_alias(
        &mut self,
        alias: &str,
        ns: Option<NsArg>,
        filter: Option<RowFilter>,
        containers_of: Option<(String, String)>,
        text_filter: Option<String>,
    ) {
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return;
        }
        let Some(gvr) = self.resolve(alias) else {
            self.err(format!("unknown resource {alias:?} (try :aliases)"));
            return;
        };
        let scope = self.scope_for(&gvr, ns);
        self.restrict_then(gvr.clone(), scope, move |c, scope| {
            let filter = filter.unwrap_or_default();
            c.open_table(gvr, scope, filter, containers_of, text_filter);
        });
    }

    fn namespaced(&self, gvr: &Gvr) -> bool {
        self.live
            .as_ref()
            .and_then(|l| l.discovery.get(gvr).map(|i| i.namespaced))
            .or_else(|| self.cfg.registry.get(gvr).map(|d| d.namespaced))
            .unwrap_or(true)
    }

    fn scope_for(&self, gvr: &Gvr, ns: Option<NsArg>) -> Namespaces {
        if !self.namespaced(gvr) {
            return Scope::Cluster.into();
        }
        ns.map_or_else(|| self.active(), Namespaces::from)
    }

    fn descriptor(&self, gvr: &Gvr) -> Option<Arc<Descriptor>> {
        let reg = &self.cfg.registry;
        reg.get(gvr)
            .or_else(|| {
                reg.iter()
                    .find(|d| d.gvr.group == gvr.group && d.gvr.resource == gvr.resource)
            })
            .map(|d| Arc::new(d.clone()))
    }

    fn open_table(
        &mut self,
        gvr: Gvr,
        scope: impl Into<Namespaces>,
        filter: RowFilter,
        containers_of: Option<(String, String)>,
        text_filter: Option<String>,
    ) {
        let listed: Namespaces = scope.into();
        let scope = listed.covering();
        let kind = if containers_of.is_some() {
            "containers"
        } else {
            gvr.resource.as_str()
        };
        if self.live.is_none() {
            // Nothing will be pushed: the saved filter and cursor go with it.
            self.restore = None;
            return;
        }
        self.prepare_table(kind, text_filter.is_some());
        let target = Target::Table {
            gvr: gvr.clone(),
            rows: filter.clone(),
            containers_of: containers_of.clone(),
        };
        let (desc, data_gvr) = if containers_of.is_some() {
            (self.descriptor(&Registry::containers_gvr()), Gvr::pods())
        } else {
            (self.descriptor(&gvr), gvr.clone())
        };
        let id = self.next_id;
        self.next_id += 1;
        let vg = view_gvr(id, &gvr);
        let namespaced = self.namespaced(&data_gvr);
        let store = Arc::new(Mutex::new(Store::new()));
        let partial = desc.as_ref().is_none_or(|d| d.source() != DataSource::Full);
        let title = match (&containers_of, &scope) {
            (Some((_, pod)), _) => format!("containers({pod})"),
            _ if matches!(listed, Namespaces::Many(_)) => {
                format!("{}({})", kind_label(&gvr), listed.label())
            }
            (None, Scope::Namespace(n)) if namespaced => format!("{}({n})", kind_label(&gvr)),
            _ => kind_label(&gvr),
        };
        let title = match title.strip_prefix(&gvr.resource) {
            Some(rest) if self.cfg.settings.ui.use_full_gvr_title => format!("{gvr}{rest}"),
            _ => title,
        };
        let title = match &filter {
            RowFilter::Selectors { fields, .. } if !fields.is_empty() => {
                format!("{title} {fields}")
            }
            _ => title,
        };
        let restriction = self.restriction.take();
        let limited = restriction.as_ref().is_some_and(|r| r.limited);
        if let Some(r) = restriction {
            self.restrictions.insert(vg.clone(), r);
        }
        let title = if limited {
            format!("{title} {}", crate::degraded::TITLE_MARK)
        } else {
            title
        };
        self.filters.insert(vg.clone(), filter.clone());
        let marked =
            self.marks_events() && containers_of.is_none() && data_gvr.resource != "events";
        // The configured sort, until the view reports the user's.
        let configured = containers_of
            .is_none()
            .then(|| self.configured_sort(&data_gvr))
            .flatten();
        let sort = Self::new_sort_probe(configured.clone());
        let opened = reapply::Opened {
            listed: listed.clone(),
            filter,
            sort: sort.clone(),
            marked,
        };
        let view = ViewState {
            scope_ns: match &scope {
                Scope::Namespace(n) => Some(n.clone()),
                _ => None,
            },
            gvr: data_gvr.clone(),
            containers_of: containers_of.clone(),
            partial,
            store: Arc::clone(&store),
            opened: Some(opened),
            ..extras::blank(ViewKind::Table, vg.clone())
        };
        if let Some((column, newest_first)) = configured {
            self.ui(UiCmd::PrepareSort {
                column,
                newest_first,
            });
        }
        self.ui(UiCmd::SortProbe(sort));
        self.push_view(
            view,
            UiCmd::PushTable {
                gvr: vg.clone(),
                title,
            },
        );
        // After the push, so that nothing it sends can arrive before the table.
        self.start_table(data_gvr.clone(), containers_of, store);
        if let Some(f) = text_filter {
            self.act(Action::SetFilter(f));
        }
        self.send_header(Rbac::Unknown);
        self.check_rbac(&data_gvr, &listed);
        if let Some(ctx) = self.view_ctx() {
            let keys = self.svc.override_keys(&ctx);
            if !keys.is_empty() {
                self.ui(UiCmd::Overrides { view: vg, keys });
            }
            self.svc.refresh_hints(ctx);
        }
        self.record(target, listed);
    }

    /// What the action layer needs to know about the top table. A mixed view
    /// gets the context of its first kind, with all of them as
    /// [`ViewCtx::peers`].
    fn view_ctx(&self) -> Option<ViewCtx> {
        let top = self.views.last()?;
        if !matches!(top.kind, ViewKind::Table) {
            return None;
        }
        if top.special == Special::Mixed {
            let peers: Vec<ViewCtx> = top
                .mixed
                .iter()
                .filter_map(|(gvr, store)| {
                    self.kind_ctx(top, gvr, store.clone(), self.descriptor(gvr), true)
                })
                .collect();
            let first = peers.first()?.clone();
            return Some(ViewCtx {
                peers: peers.into(),
                ..first
            });
        }
        let plain = top.special == Special::None && top.containers_of.is_none();
        let descriptor = if plain {
            self.descriptor(&top.gvr)
        } else if top.containers_of.is_some() {
            self.descriptor(&Registry::containers_gvr())
        } else {
            None
        };
        self.kind_ctx(top, &top.gvr, top.store.clone(), descriptor, plain)
    }

    /// The context for rows of `gvr` shown in `top`.
    fn kind_ctx(
        &self,
        top: &ViewState,
        gvr: &Gvr,
        store: Arc<Mutex<Store>>,
        descriptor: Option<Arc<Descriptor>>,
        plain: bool,
    ) -> Option<ViewCtx> {
        let live = self.live.as_ref()?;
        let info = live.discovery.get(gvr);
        let mut short_names = info.map(|i| i.short_names.clone()).unwrap_or_default();
        for (alias, target) in &self.cfg.aliases {
            if self.resolve(target).as_ref() == Some(gvr) {
                short_names.push(alias.clone());
            }
        }
        let user = self
            .cfg
            .kubeconfigs
            .context(&live.context)
            .and_then(|c| c.user);
        let sources = self.cfg.kubeconfigs.sources();
        let kubeconfig = (!sources.is_empty()).then(|| {
            sources
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(":")
        });
        Some(ViewCtx {
            view_gvr: top.view_gvr.clone(),
            gvr: gvr.clone(),
            descriptor,
            scope_ns: top.scope_ns.clone(),
            store,
            client: live.session.client().clone(),
            discovery: live.discovery.clone(),
            access: live.access.clone(),
            read_only: self.state.read_only,
            singular: info.map(|i| i.singular.clone()).unwrap_or_default(),
            short_names,
            cluster: k9rs_plugin::ClusterInfo {
                context: Some(live.context.clone()),
                cluster: Some(live.cluster.clone()),
                user,
                groups: None,
                kubeconfig,
            },
            plain,
            pod: top.containers_of.clone(),
            exec: ExecEnv {
                settings: self.cfg.exec.clone(),
                config_dir: self.cfg.config_dir.clone(),
                forwards: Some(live.forwards.forwards()),
            },
            peers: Arc::from([]),
        })
    }

    // -------------------------------------------------------- static tables

    fn push_static(
        &mut self,
        title: &str,
        special: Special,
        cols: Vec<ColumnSpec>,
        rows: Vec<(String, Vec<String>)>,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        let vg = view_gvr(id, &Gvr::new("k9rs.local", "v1", title));
        let rows: Vec<Row> = rows
            .into_iter()
            .map(|(name, cells)| Row {
                key: ObjectKey::new(vg.clone(), None, name),
                cells: cells.into_iter().map(CellValue::Text).collect(),
                health: Health::Unknown,
                labels: k9rs_core::Labels::default(),
            })
            .collect();
        let view = extras::blank(ViewKind::Table, vg.clone());
        let view = ViewState { special, ..view };
        self.push_view(
            view,
            UiCmd::PushTable {
                gvr: vg.clone(),
                title: title.to_owned(),
            },
        );
        self.act(Action::SetColumns(vg.clone(), cols));
        self.act(Action::TableDelta(vg, Delta::reset(rows)));
    }

    fn push_contexts(&mut self) {
        let cur = self.live.as_ref().map(|l| l.context.clone());
        let pinned = self.pinned_contexts();
        let mut rows: Vec<(String, Vec<String>)> = self
            .cfg
            .kubeconfigs
            .contexts()
            .into_iter()
            .map(|c| {
                let mark = if cur.as_deref() == Some(&c.name) {
                    "*"
                } else {
                    ""
                };
                (
                    c.name.clone(),
                    vec![
                        format!("{}{mark}", c.name),
                        c.cluster,
                        c.user.unwrap_or_default(),
                        c.namespace.unwrap_or_default(),
                        c.server.unwrap_or_default(),
                    ],
                )
            })
            .collect();
        let mut cols = ["NAME", "CLUSTER", "USER", "NAMESPACE", "SERVER"]
            .map(ColumnSpec::text)
            .to_vec();
        // The keys, only once something is pinned.
        if !pinned.is_empty() {
            cols.push(ColumnSpec::text("PIN"));
            for (name, cells) in &mut rows {
                let slot = pinned.iter().position(|p| p == name);
                cells.push(slot.map_or_else(String::new, |i| format!("alt-{}", i + 1)));
            }
        }
        self.push_static("contexts", Special::Contexts, cols, rows);
        let rename = self
            .svc
            .keys()
            .first(crate::keys::Scope::Table, "context.rename");
        if let (Some(key), Some(view)) = (rename, self.views.last()) {
            self.ui(UiCmd::Hints {
                view: view.view_gvr.clone(),
                hints: vec![KeyHint::new(key, "rename")],
            });
        }
    }

    fn push_aliases(&mut self) {
        let Some(l) = &self.live else {
            self.err("not connected");
            return;
        };
        let mut rows: Vec<(String, Vec<String>)> = Vec::new();
        for (g, i) in l.discovery.iter().filter(|(_, i)| i.preferred) {
            let mut names = vec![
                g.resource.clone(),
                i.singular.clone(),
                i.kind.to_lowercase(),
            ];
            names.extend(i.short_names.iter().cloned());
            names.sort();
            names.dedup();
            rows.push((g.resource.clone(), vec![names.join(","), g.to_string()]));
        }
        for (a, t) in &self.cfg.aliases {
            rows.push((a.clone(), vec![a.clone(), t.clone()]));
        }
        rows.sort();
        let cols = ["ALIASES", "RESOURCE"].map(ColumnSpec::text).to_vec();
        self.push_static("aliases", Special::Aliases, cols, rows);
    }

    fn push_help(&mut self) {
        let keys = self.svc.keys();
        let rows = [
            (
                ":pods [ns] [-l sel] [@ctx] [/filter]",
                "open a resource list (any order; aliases may have arguments)",
            ),
            (":pods,svc / :workloads", "several kinds in one table"),
            (
                "{history.back} / {history.forward} / :history",
                "back / forward / visited views",
            ),
            ("{history.last}", "the previous view (again to come back)"),
            (
                "{tab.new} / {tab.close} (:tab, :tabclose)",
                "new tab of this view / close the tab",
            ),
            (
                "{tab.next} / {tab.prev}, {tab.go_1}-{tab.go_9}",
                "next / previous tab, tab by number",
            ),
            (
                "{pane.split_vertical} / {pane.split_horizontal} (:vsplit, :split)",
                "split side by side / one above the other",
            ),
            (
                "{pane.focus_next} / {pane.close} (:focus, :close)",
                "focus the next pane / close the pane",
            ),
            ("{palette}", "command palette"),
            ("{help} / {aliases}", "this help / aliases (again to close)"),
            (
                "{header.toggle} / {crumbs.toggle}",
                "hide or show the header / breadcrumbs",
            ),
            ("{table.save}", "save the table as CSV"),
            ("{sanitize} (pods)", "delete the completed and failed pods"),
            ("{used_by}", "what uses this config map, secret, account, …"),
            (
                "{table.copy_namespace} / {table.warp}",
                "copy the row's namespace / show the kind in it",
            ),
            (
                "{context.rename} (:ctx)",
                "rename a context (writes the kubeconfig)",
            ),
            (
                "{logs:logs.mark} / {logs:logs.all_containers} (logs)",
                "mark the place / all containers or one",
            ),
            (
                "{logs:logs.save} / {logs:logs.column_lock} (logs)",
                "save to a file / lock the columns",
            ),
            ("{table.faults}", "show only unhealthy rows"),
            ("{table.hide_completed}", "hide or show completed pods"),
            ("ctrl-s (filter)", "save the filter for this kind"),
            ("{table.events}", "events of the selected object"),
            ("{shell} / {attach}", "shell (node shell on nodes) / attach"),
            ("{port_forward}", "port-forward"),
            ("{delete} (:pf)", "stop a port-forward"),
            ("{table.xray}", "relationship tree of the selected object"),
            ("{table.columns}", "choose the columns of this kind"),
            ("{table.warnings}", "mark rows with recent warning events"),
            (
                "{table.explain} / :explain <kind>[.field]",
                "schema browser: enter into, backspace up, / search fields",
            ),
            (
                "enter (:helm)",
                "release history; {helm.values}/{helm.manifest}/{helm.notes}: values, manifest, notes",
            ),
            ("{node.debug} (nodes)", "node debug: a pod on the node, then attach"),
            ("{debug} (pods)", "add a debug container and attach"),
            ("{transfer} (pods)", "copy files to or from a container"),
            ("{create}", "create from a template in $EDITOR"),
            ("{table.enter}", "drill down"),
            ("{detail:detail.diff} (YAML)", "diff against last-applied"),
            ("{yaml} / {describe}", "YAML / describe the selected row"),
            (
                "{namespace.all} / {namespace.favorite_1}-{namespace.favorite_9}",
                "all namespaces / favourite namespace",
            ),
            (
                "{logs} / {logs_previous}",
                "logs / previous logs (pods, containers, workloads)",
            ),
            (
                "{logs:logs.tail}-{logs:logs.since_1h} (logs)",
                "tail, head, last 1m, 5m, 15m, 30m, 1h",
            ),
            (
                "{logs:logs.json} / {logs:logs.level} / {logs:logs.sources} (logs)",
                "JSON pretty, level filter, sources",
            ),
            (
                "{logs:logs.pipe} (logs)",
                "pipe the shown lines into a command",
            ),
            ("{logs:logs.jaq} (logs)", "jaq expression over JSON lines"),
            ("{decode}", "decode a secret (again to toggle back)"),
            (
                "{table.copy}",
                "copy the name or view text (on nodes: cordon, unless read-only)",
            ),
            ("{delete} / {edit} / …", "actions: see the footer"),
            ("{prompt.filter}", "filter (regex, !inverse, -l selector)"),
            (
                "{view.back} / {view.quit}",
                "back / at the bottom: close the pane or tab, else quit",
            ),
        ]
        .into_iter()
        .map(|(k, v)| {
            let (k, v) = (keys.expand(k), keys.expand(v));
            // Unbound actions would otherwise share a row name.
            (format!("{k} {v}"), vec![k, v])
        })
        .chain(command::COMMANDS.iter().filter(|c| c.everywhere).map(|c| {
            let names = c.names.iter().map(|n| format!(":{n}")).take(2);
            let usage = format!("{} {}", names.collect::<Vec<_>>().join(" / "), c.args);
            let usage = usage.trim_end().to_owned();
            (usage.clone(), vec![usage, c.help.to_owned()])
        }))
        .chain(self.cfg.hotkeys.iter().map(|h| {
            let what = if h.description.is_empty() {
                format!(":{}", h.command)
            } else {
                format!("{} (:{})", h.description, h.command)
            };
            (h.name.clone(), vec![h.short_cut.clone(), what])
        }))
        .collect::<Vec<_>>();
        let cols = ["KEY", "ACTION"].map(ColumnSpec::text).to_vec();
        self.push_static("help", Special::Help, cols, rows);
    }

    /// The `:pf` view.
    fn push_forwards(&mut self) {
        let Some(live) = &self.live else {
            self.err("not connected");
            return;
        };
        let forwards = live.forwards.forwards();
        self.push_static("portforwards", Special::Forwards, pf::columns(), Vec::new());
        if let Some(top) = self.views.last_mut() {
            let task = tokio::spawn(pf::run_view(
                top.view_gvr.clone(),
                forwards,
                self.actions.clone(),
            ));
            top.task = Some(TaskGuard(task));
        }
    }

    // ------------------------------------------------------- ctx / ns switch

    fn switch_context(&mut self, name: &str, then: Option<ResourceCmd>) {
        if self.cfg.kubeconfigs.context(name).is_none() {
            self.err(format!("context {name:?} not found"));
            return;
        }
        // Drop the old session cleanly: views (and their watches) first.
        let mut others = self.other_specs();
        // A switch that had not arrived yet: its panes are still wanted.
        if let Some(superseded) = self.connecting.take()
            && others.is_empty()
        {
            others = superseded.others;
        }
        self.drop_other_views();
        self.svc.reset();
        self.views.clear();
        self.replacing = None;
        self.filters.clear();
        self.restrictions.clear();
        // Asked of the context being left.
        self.drop_requests();
        self.typed_next = None;
        self.pick = None;
        self.pipe.forget();
        self.cancel_compare();
        self.live = None;
        self.cfg.namespace = None;
        self.ui(UiCmd::ResetAll);
        self.apply_skin(name);
        self.ui(UiCmd::Header(HeaderInfo {
            context: name.to_owned(),
            ..HeaderInfo::default()
        }));
        self.push_text(
            "connecting",
            format!("Connecting to {name}…\n\n`:ctx` picks another context, `:q` quits."),
        );
        self.act(Action::Status(format!("connecting to {name}…")));
        self.begin_connect(connect::Arrival {
            context: Some(name.to_owned()),
            switched: true,
            then,
            others,
            note: None,
            typed: None,
        });
    }

    /// Pick the skin of context `name` (its own, else `ui.skin`).
    fn apply_skin(&mut self, name: &str) {
        let (Some(themes), Some(info)) = (&self.cfg.themes, self.cfg.kubeconfigs.context(name))
        else {
            return;
        };
        let choice = themes.for_context(&info.cluster, name);
        if let Some(w) = choice.warning {
            self.err(w);
        }
        self.cfg.theme = choice.theme.clone();
        self.ui(UiCmd::Theme(Box::new(choice.theme)));
    }

    /// Make `ns` the active namespace: persisted, and remembered as a favourite.
    fn use_namespace(&mut self, ns: Scope) {
        self.use_active(ns.into());
    }

    fn use_active(&mut self, ns: Namespaces) {
        self.set_active(ns);
        if let Scope::Namespace(n) = &self.namespace {
            self.favorites.visit(n);
        }
        self.metrics_fallback(&Scope::AllNamespaces.into());
        self.persist_namespace();
    }

    /// Where pod usage is asked for when RBAC refuses it cluster-wide: the
    /// namespaces chosen in `asked`, else the default one and the favourites.
    fn metrics_fallback(&self, asked: &Namespaces) {
        let Some(live) = &self.live else { return };
        live.metrics
            .set_fallback_namespaces(crate::degraded::candidates(
                asked,
                live.session.default_namespace(),
                &self.favorites.keys(),
            ));
    }

    /// `w` (k9s): all of the top table's kind in the row's namespace, on a
    /// fresh stack.
    fn warp(&mut self, namespace: String) {
        let Some(top) = self.views.last() else { return };
        if top.special != Special::None || top.containers_of.is_some() {
            return;
        }
        let gvr = top.gvr.clone();
        if !self.namespaced(&gvr) {
            return;
        }
        let scope = Scope::Namespace(namespace);
        self.use_namespace(scope.clone());
        self.reset_views();
        self.open_table(gvr, scope, RowFilter::None, None, None);
    }

    fn set_namespace(&mut self, ns: NsArg) {
        self.use_active(ns.into());
        self.send_header(Rbac::Unknown);
        self.act(Action::Status(format!("namespace: {}", self.ns_label())));
        self.reopen_top(|_| {});
    }

    /// Is `key` one of the namespace keys (`0` all, `1`..`9` favourites) on a
    /// namespaced resource table?
    fn namespace_key(&self, ctx: &ViewCtx, key: Key, selection: &Selection) -> Option<NsArg> {
        let top = self.views.last()?;
        let releases = matches!(
            top.extra,
            Extra::Helm {
                page: crate::helm_view::Page::Releases,
                ..
            }
        );
        let mixed = top.special == Special::Mixed;
        let namespaced = mixed || (ctx.plain || releases) && self.namespaced(&top.gvr);
        let taken = || {
            let overrides = self.svc.override_keys(ctx);
            let selected = selection.key.as_ref();
            crate::actions::overridden(&overrides, &ctx.view_gvr, selected, key)
        };
        if !namespaced || key.ctrl || key.alt || taken() {
            return None;
        }
        let KeyCode::Char(c) = key.code else {
            return None;
        };
        match c.to_digit(10)? {
            0 => Some(NsArg::All),
            n => self
                .favorites
                .keys()
                .into_iter()
                .nth(usize::try_from(n - 1).ok()?)
                .map(NsArg::Named),
        }
    }

    /// Replace the top namespaced table by the same kind in the (new)
    /// namespace, then run `then`, which may wait for an access review.
    fn reopen_top(&mut self, then: impl FnOnce(&mut Self) + Send + 'static) {
        let Some(top) = self.views.last() else {
            return then(self);
        };
        if matches!(
            top.extra,
            Extra::Helm {
                page: crate::helm_view::Page::Releases,
                ..
            }
        ) {
            let scope = self.active();
            self.replacing_next = true;
            self.open_helm_table_then(
                crate::helm_view::Page::Releases,
                scope,
                crate::helm_view::SharedHelm::default(),
                then,
            );
            return;
        }
        if let Some(Target::Mixed { title, kinds }) = top.loc.as_ref().map(|l| l.target.clone()) {
            let scope = self.active();
            self.replacing_next = true;
            self.open_mixed(title, kinds, scope, None, then);
            return;
        }
        if !matches!(top.kind, ViewKind::Table) || top.special != Special::None {
            return then(self);
        }
        let (gvr, containers) = (top.gvr.clone(), top.containers_of.clone());
        if containers.is_some() || !self.namespaced(&gvr) {
            return then(self);
        }
        let filter = self.row_filter(&top.view_gvr);
        let scope = self.active();
        self.replacing_next = true;
        self.restrict_then(gvr.clone(), scope, move |c, scope| {
            c.open_table(gvr, scope, filter, None, None);
            then(c);
        });
    }

    /// Close the top view, to open another in its place. The UI swaps them
    /// when the other one is pushed; [`Self::flush_replacing`] closes it if
    /// none is.
    fn replace_top(&mut self) {
        self.flush_replacing();
        if let Some(v) = self.views.pop() {
            self.forget_view(&v);
            self.replacing = Some(v.id);
        }
    }

    /// Nothing took the place of the view [`Self::replace_top`] dropped.
    fn flush_replacing(&mut self) {
        if let Some(id) = self.replacing.take() {
            self.ui(UiCmd::PopView(id));
        }
    }

    /// Show `view` and tell the UI to, with `push`. Every view goes through
    /// here: it gets the identity the two sides name it by.
    fn push_view(&mut self, mut view: ViewState, push: UiCmd) {
        view.id = self.next_view;
        self.next_view += 1;
        let tag = UiCmd::Tag {
            id: view.id,
            under: self.top_id(),
            replaces: self.replacing.take(),
        };
        self.views.push(view);
        self.ui(tag);
        self.ui(push);
    }

    fn top_id(&self) -> Option<ViewId> {
        self.views.last().map(|v| v.id)
    }

    /// Give the top view the task that feeds it.
    fn set_task(&mut self, task: TaskGuard) {
        if let Some(top) = self.views.last_mut() {
            top.task = Some(task);
        }
    }

    /// Start the live task of the table just pushed.
    fn start_table(
        &mut self,
        data_gvr: Gvr,
        containers_of: Option<(String, String)>,
        store: Arc<Mutex<Store>>,
    ) {
        let Some(top) = self.views.last() else { return };
        let Some(opened) = &top.opened else { return };
        let task = self.spawn_table(top.view_gvr.clone(), data_gvr, opened, containers_of, store);
        if let Some(task) = task {
            self.set_task(task);
        }
    }

    /// Throw every view away.
    fn reset_views(&mut self) {
        for v in std::mem::take(&mut self.views) {
            self.forget_view(&v);
        }
        self.replacing = None;
        self.ui(UiCmd::ResetAll);
    }

    /// Drop what is kept about a closed view.
    fn forget_view(&mut self, v: &ViewState) {
        self.filters.remove(&v.view_gvr);
        self.restrictions.remove(&v.view_gvr);
    }

    /// The user closed `closed`: they go, with whatever was put on them since.
    fn views_closed(&mut self, closed: &[ViewId]) {
        if let Some(at) = self.views.iter().position(|v| closed.contains(&v.id)) {
            for v in self.views.split_off(at.max(1)) {
                self.forget_view(&v);
            }
        }
        self.closed_views();
        self.recheck_limits();
    }

    // ------------------------------------------------------------- selection

    async fn select(&mut self, key: &str, intent: Intent) {
        let Some(top) = self.views.last() else { return };
        if matches!(top.kind, ViewKind::Tree) {
            self.node_select(key, intent).await;
            return;
        }
        if !matches!(top.kind, ViewKind::Table) {
            return;
        }
        let name_part = key.rsplit_once('/').map_or(key, |(_, n)| n).to_owned();
        // Rows of mixed views say which kind they are: `<gvr>|ns/name`.
        let (row_kind, key) = key
            .split_once('|')
            .map_or((None, key), |(g, k)| (Some(g), k));
        match top.special {
            Special::Contexts => {
                if intent == Intent::Drill {
                    self.switch_context(key, None);
                }
                return;
            }
            Special::Aliases => {
                if intent == Intent::Drill {
                    self.open_alias(&name_part, None, None, None, None);
                }
                return;
            }
            Special::Helm => {
                self.helm_select(key, intent);
                return;
            }
            Special::Forwards => return,
            // Help rows are text, not objects.
            Special::Help => return,
            Special::Warnings => {
                if intent == Intent::Drill {
                    self.open_problem(&name_part);
                }
                return;
            }
            Special::History => {
                if intent == Intent::Drill
                    && let Some(place) = key.parse().ok().and_then(|i: usize| top.listed.get(i))
                {
                    let place = place.clone();
                    self.history_jump(place);
                }
                return;
            }
            Special::UsedBy => {
                // The key is `<gvr>|ns/name`, split above.
                if let Some(kind) = row_kind
                    && intent == Intent::Drill
                    && let Some((ns, name)) = key.split_once('/')
                {
                    self.open_user(kind, ns, name);
                }
                return;
            }
            Special::Events | Special::Mixed | Special::None => {}
        }
        let (ns, name) = match key.split_once('/') {
            Some((ns, n)) => (Some(ns.to_owned()), n.to_owned()),
            None => (None, key.to_owned()),
        };
        let mut gvr = top.gvr.clone();
        let mut partial = top.partial;
        let in_containers = top.containers_of.is_some();
        let lookup = |s: &ViewState| -> Option<Arc<PackedObject>> {
            let st = s.store.lock().unwrap_or_else(PoisonError::into_inner);
            match &s.containers_of {
                // Container rows resolve to their pod.
                Some((pns, pname)) => st.get(&(Some(pns.clone()), pname.clone())).cloned(),
                None => st.get(&(ns.clone(), name.clone())).cloned(),
            }
        };
        let found = if let Some(kind) = row_kind {
            let at = (ns.clone(), name.clone());
            top.mixed
                .iter()
                .find(|(g, _)| g.to_string() == kind)
                .and_then(|(g, s)| {
                    gvr = g.clone();
                    s.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get(&at)
                        .cloned()
                })
        } else {
            top.store_lookup(&lookup)
        };
        if row_kind.is_some() {
            // Mixed views watch what their rows need, as tables do.
            partial = !crate::multi::needs_objects(self.descriptor(&gvr).as_deref());
        }
        // A partial store holds only what the rows show: GET the object.
        let obj = if partial {
            None
        } else {
            let Some(obj) = found else {
                self.err(format!("{key} is gone"));
                return;
            };
            Some(Arc::new(obj.value()))
        };
        let row = RowRef {
            gvr,
            namespace: ns,
            name,
            key: key.to_owned(),
            in_containers,
        };
        self.show(intent, row, obj).await;
    }

    /// Show what `intent` asks for of `row`. What is not at hand (`obj`, and
    /// what a description adds to it) is read first, in the background.
    async fn show(&mut self, intent: Intent, row: RowRef, obj: Option<Arc<Value>>) {
        let describe = intent == Intent::Describe;
        if let Some(obj) = obj.clone().filter(|_| !describe) {
            self.open_intent(intent, row, obj, Related::default()).await;
            return;
        }
        let Some(live) = &self.live else { return };
        let client = live.session.client().clone();
        let kind = live.discovery.get(&row.gvr).map(|i| i.kind.clone());
        let get = {
            let (gvr, ns, name) = (row.gvr.clone(), row.namespace.clone(), row.name.clone());
            async move {
                let obj = if let Some(obj) = obj {
                    obj
                } else {
                    let ns = ns.as_deref();
                    Arc::new(cluster::fetch_object(&client, &gvr, ns, &name).await?)
                };
                let related = if describe {
                    fetch::describe_related(&client, &gvr, kind.as_deref(), &obj).await
                } else {
                    Related::default()
                };
                Ok::<_, String>((obj, related))
            }
        };
        self.fetch(get, move |c, got| {
            Box::pin(async move {
                match got {
                    Ok((obj, related)) => c.open_intent(intent, row, obj, related).await,
                    Err(e) => c.err(e),
                }
            })
        });
    }

    /// Show what `intent` asks for of `obj`, the object of `row`.
    async fn open_intent(
        &mut self,
        intent: Intent,
        row: RowRef,
        obj: Arc<Value>,
        related: Related,
    ) {
        let RowRef {
            gvr,
            namespace: ns,
            key,
            in_containers,
            ..
        } = row;
        let key = key.as_str();
        // The name of the row, which in a container list is the container.
        let name = key.rsplit_once('/').map_or(key, |(_, n)| n).to_owned();
        match intent {
            Intent::Yaml | Intent::Describe => {
                let label = if intent == Intent::Yaml {
                    "yaml"
                } else {
                    "describe"
                };
                let view = if intent == Intent::Yaml {
                    ObjectView::Yaml { decoded: false }
                } else {
                    ObjectView::Describe
                };
                self.push_detail(
                    format!("{label} {key}"),
                    gvr.clone(),
                    &obj,
                    intent,
                    false,
                    related,
                );
                self.record_object(&gvr, &obj, view);
            }
            Intent::Decode => {
                if secret::is_secret(&gvr) {
                    self.push_detail(
                        format!("decoded {key}"),
                        gvr.clone(),
                        &obj,
                        Intent::Yaml,
                        true,
                        Related::default(),
                    );
                    self.record_object(&gvr, &obj, ObjectView::Yaml { decoded: true });
                } else {
                    self.act(Action::Status("x decodes secrets only".into()));
                }
            }
            Intent::Logs | Intent::PreviousLogs => {
                let previous = intent == Intent::PreviousLogs;
                let choices = (!in_containers && gvr.is_core() && gvr.resource == "pods")
                    .then(|| logs::container_choices(&obj))
                    .flatten();
                if let Some(containers) = choices {
                    self.pick_container(gvr, obj, containers, previous);
                } else {
                    let container = in_containers.then(|| name.clone());
                    self.open_logs(&gvr, &obj, container, previous).await;
                }
            }
            Intent::Drill => match self.cfg.jumps.get(&gvr.to_string()).cloned() {
                Some(rule) if !in_containers => self.jump(&rule, &obj),
                _ => self.do_drill(&gvr, &obj, ns),
            },
            Intent::Events => self.open_events(&gvr, &obj),
            // Copying needs only the clipboard; the root does it.
            Intent::Copy => {}
            Intent::ShowNode => self.show_node(&obj),
            Intent::ShowForwards => {
                self.show_forwards(&gvr, &obj, in_containers.then_some(name.as_str()));
            }
            Intent::JumpOwner => self.jump_owner(&obj),
            Intent::UsedBy => self.used_by(&gvr, &obj),
            Intent::ReplicaSets => self.show_replica_sets(&obj),
        }
    }

    fn push_detail(
        &mut self,
        title: String,
        gvr: Gvr,
        obj: &Value,
        intent: Intent,
        decoded: bool,
        related: Related,
    ) {
        let detail = Detail {
            obj: obj.clone(),
            intent,
            related,
        };
        let text = self.detail_text(&gvr, &detail, decoded);
        let view = ViewState {
            detail: Some(detail),
            decoded,
            ..extras::blank(ViewKind::Detail, gvr)
        };
        self.push_view(view, UiCmd::PushDetail { title, text });
    }

    /// A text view of `text` that shows no object.
    fn push_text(&mut self, title: &str, text: String) {
        let gvr = Gvr::new("k9rs.local", "v1", title);
        let view = extras::blank(ViewKind::Detail, gvr);
        let title = title.to_owned();
        self.push_view(view, UiCmd::PushDetail { title, text });
    }

    /// Re-render the top detail view (after `m` or `x`).
    fn refresh_detail(&self) {
        let Some(top) = self.views.last() else { return };
        if let Some(detail) = &top.detail {
            let text = self.detail_text(&top.gvr, detail, top.decoded);
            let view = Some(top.id);
            self.ui(UiCmd::SetDetailText { view, text });
        }
    }

    /// Ask which container's logs to read.
    fn pick_container(
        &mut self,
        gvr: Gvr,
        pod: Arc<Value>,
        containers: Vec<String>,
        previous: bool,
    ) {
        let token = PICKER_TOKENS + self.next_id;
        self.next_id += 1;
        let items = std::iter::once(ALL_CONTAINERS.to_owned())
            .chain(containers.iter().cloned())
            .collect();
        self.pick = Some(ContainerPick {
            token,
            view: self.top_id(),
            gvr,
            pod,
            containers,
            previous,
        });
        self.ui(UiCmd::Dialog {
            token,
            dialog: Box::new(PickerDialog::new("Logs of which container?", items)),
        });
    }

    /// The answer of the container picker.
    async fn picked(&mut self, pick: ContainerPick, value: Option<DialogValue>) {
        let Some(DialogValue::Picked(i)) = value else {
            return;
        };
        if pick.view != self.top_id() {
            return;
        }
        // Item 0 is "all containers".
        let container = i
            .checked_sub(1)
            .and_then(|i| pick.containers.get(i).cloned());
        self.open_logs(&pick.gvr, &pick.pod, container, pick.previous)
            .await;
    }

    // ------------------------------------------------------------------ logs

    async fn open_logs(
        &mut self,
        gvr: &Gvr,
        obj: &Value,
        container: Option<String>,
        previous: bool,
    ) {
        let Some(live) = &self.live else { return };
        let request = if gvr.is_core() && gvr.resource == "pods" {
            logs::pod_request(obj, container.as_deref(), previous)
        } else if let Some(sel) = logs::workload_selector(gvr, obj) {
            // Following watches the selector; previous logs need the pods now.
            if previous {
                let client = live.session.client().clone();
                let ns = obj
                    .pointer("/metadata/namespace")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let (gvr, obj) = (gvr.clone(), obj.clone());
                let get = {
                    let sel = sel.clone();
                    async move { cluster::pod_names(&client, &ns, &sel).await }
                };
                self.fetch(get, move |c, pods| {
                    Box::pin(async move {
                        match pods {
                            Ok(pods) if pods.is_empty() => c.err(format!("no pods match {sel}")),
                            Ok(pods) => {
                                let request = logs::workload_request(&obj, &sel, &pods, true);
                                c.push_logs(&gvr, &obj, request, None, true);
                            }
                            Err(e) => c.err(e),
                        }
                    })
                });
                return;
            }
            logs::workload_request(obj, &sel, &[], false)
        } else {
            self.act(Action::Status(format!(
                "logs are not available for {}",
                gvr.resource
            )));
            return;
        };
        self.push_logs(gvr, obj, request, container, previous);
    }

    fn push_logs(
        &mut self,
        gvr: &Gvr,
        obj: &Value,
        request: Option<logs::LogRequest>,
        container: Option<String>,
        previous: bool,
    ) {
        let Some(request) = request else {
            self.err("cannot work out which pod to read");
            return;
        };
        let view = ObjectView::Logs {
            container: container.clone(),
            previous,
        };
        let task_actions = self.task_actions();
        let Some(live) = &self.live else { return };
        let client = live.session.client().clone();
        let window = logs::Window::from_config(&self.cfg.logger);
        let (session, shared) = LogSession::start(
            &client,
            request,
            &self.cfg.logger,
            window,
            &self.cfg.theme,
            &self.cfg.logs,
            task_actions,
        );
        self.set_log_save_dir(&shared);
        let view_state = ViewState {
            log: Some(session),
            ..extras::blank(ViewKind::Log, gvr.clone())
        };
        self.push_view(view_state, UiCmd::PushLog(shared));
        self.record_object(gvr, obj, view);
    }

    /// A time-window key in the log view: read again with the new window.
    fn restart_logs(&mut self, window: logs::Window) {
        let task_actions = self.task_actions();
        let (Some(live), Some(top)) = (&self.live, self.views.last_mut()) else {
            return;
        };
        if let Some(session) = &mut top.log {
            session.restart(
                live.session.client(),
                &self.cfg.logger,
                window,
                task_actions,
            );
        }
    }

    /// `a` in the log view (k9s): every container of the pod, or back.
    fn toggle_all_containers(&mut self) {
        let task_actions = self.task_actions();
        let (Some(live), Some(top)) = (&self.live, self.views.last_mut()) else {
            return;
        };
        let Some(session) = &mut top.log else {
            return self.err("all-containers works in a log view");
        };
        let logger = &self.cfg.logger;
        match session.toggle_all_containers(live.session.client(), logger, task_actions) {
            Ok(true) => self.act(Action::Status("all containers".into())),
            Ok(false) => self.act(Action::Status("one container".into())),
            Err(why) => self.act(Action::Status(why.into())),
        }
    }

    fn do_drill(&mut self, gvr: &Gvr, obj: &Value, _ns: Option<String>) {
        match drill::drill(gvr, obj) {
            Some(Drill::Containers { namespace, name }) => {
                self.open_table(
                    Registry::containers_gvr(),
                    Scope::Namespace(namespace.clone()),
                    RowFilter::None,
                    Some((namespace, name)),
                    None,
                );
            }
            Some(Drill::Kind {
                show,
                namespace,
                filter,
            }) => {
                let ns = namespace.map(NsArg::Named).or(Some(NsArg::All));
                self.open_alias(&show, ns, Some(filter), None, None);
            }
            Some(Drill::Namespace(n)) => {
                self.use_namespace(Scope::Namespace(n));
                self.reset_views();
                self.open_alias("pods", None, None, None, None);
            }
            Some(Drill::CustomResources(g)) => {
                let scope = self.scope_for(&g, None);
                self.open_table(g, scope, RowFilter::None, None, None);
            }
            None => self.act(Action::Status("nothing to drill into".into())),
        }
    }

    fn detail_text(&self, gvr: &Gvr, detail: &Detail, decoded: bool) -> String {
        let Detail {
            obj,
            intent,
            related,
        } = detail;
        let mut obj = if decoded {
            secret::decode(obj)
        } else {
            obj.clone()
        };
        // Watched and listed objects carry no `kind`; discovery knows it.
        let kind = self
            .live
            .as_ref()
            .and_then(|l| l.discovery.get(gvr))
            .map(|i| i.kind.clone());
        if let Some(kind) = kind {
            fill_type_meta(&mut obj, "", &kind);
        }
        if *intent == Intent::Describe {
            fill_type_meta(&mut obj, &gvr.api_version(), "");
            return describe::describe(gvr, &obj, related, Timestamp::now());
        }
        if !self.show_managed {
            strip_managed_fields(&mut obj);
        }
        // It repeats the values, so it is shown only with them.
        let hidden = !decoded && redact::drop_secret_last_applied(&mut obj, gvr);
        let mut text = serde_saphyr::to_string(&obj).unwrap_or_else(|e| format!("# {e}"));
        if hidden {
            text.insert_str(0, "# last-applied-configuration hidden; x shows it\n");
        }
        if decoded {
            text.insert_str(0, "# values decoded; x toggles back\n");
        }
        text
    }
}

impl ViewState {
    fn store_lookup(
        &self,
        f: &dyn Fn(&ViewState) -> Option<Arc<PackedObject>>,
    ) -> Option<Arc<PackedObject>> {
        f(self)
    }
}

impl AppController {
    /// Point a log view's save command at the screen-dump directory
    /// (`screenDumpDir`) of the current cluster and context.
    pub(crate) fn set_log_save_dir(&self, shared: &crate::logs::SharedLog) {
        let place = self
            .live
            .as_ref()
            .map(|l| (l.cluster.as_str(), l.context.as_str()));
        if let Some(dir) = self.cfg.dump_dir(place) {
            shared.lock().set_save_dir(dir);
        }
    }
}
