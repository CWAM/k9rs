//! [`AppController`]: owns the cluster session and everything derived from it,
//! turns commands and selections into views, and feeds the TUI.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use k9rs_config::k9s::settings::Logger;
use k9rs_config::k9s::{Jump, K9sSettings};
use k9rs_core::{Action, Gvr, Key, KeyCode, Related, Scope};
use k9rs_kube::{
    AccessCache, ClusterSession, ConnectOptions, Discovery, DiscoveryWatcher, Kubeconfigs,
    MetricsClient, PermissionWatcher,
};
use k9rs_resources::Registry;
use k9rs_tui::{DialogValue, Selection, Theme};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;

use crate::actions::{ActionService, Runtime};
use crate::command::NsArg;
use crate::config_errors::Problem;
use crate::drill::RowFilter;
use crate::favorites::Favorites;
use crate::history::{History, Location};
use crate::hotkeys::Hotkeys;
use crate::keys::Press;
use crate::kubeconfig_watch::KubeconfigWatcher;
use crate::live::{Store, StoreKey, TaskGuard};
use crate::logs::LogSession;
use crate::msg::{CtlMsg, Intent, UiCmd, ViewId};
use crate::palette::Recent;
use crate::pf::{self, PfSession};
use crate::shell::ExecSettings;
use crate::theme_setup::ThemeSource;
use crate::{secret, user_config};

mod commands;
mod configured;
mod connect;
mod detail;
mod explain;
mod extras;
mod fetches;
mod gaps;
mod header;
mod log_views;
mod namespaces;
mod pages;
mod panels;
mod panes;
mod pins;
mod reapply;
mod recall;
mod related;
mod rename;
mod select;
mod stack;
mod tables;
mod used_by;
mod why;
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
    /// The hint of the first `401 Unauthorized` (ADR-0016).
    unauthorized: Option<watch::Receiver<Option<&'static str>>>,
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
pub(crate) const DISCOVERY_TTL: std::time::Duration = std::time::Duration::from_mins(10);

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
    /// The state changes the watches saw in this context.
    timeline: crate::why_view::SharedTimeline,
    /// A row intent a command asked for, run once the command is done.
    queued: Option<(String, Intent)>,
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
            timeline: crate::why_view::SharedTimeline::default(),
            queued: None,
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
            let (watcher, auth, permissions, unauthorized) = match self.live.as_mut() {
                Some(l) => (
                    l.watcher.as_mut(),
                    l.auth.as_mut(),
                    l.permissions.as_mut(),
                    l.unauthorized.as_mut(),
                ),
                None => (None, None, None, None),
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
            // Once per session: the hint is set once.
            let hinted = async {
                if let Some(rx) = unauthorized
                    && rx.changed().await.is_ok()
                    && let Some(hint) = *rx.borrow_and_update()
                {
                    return hint;
                }
                std::future::pending().await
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
                hint = hinted => self.act(Action::Status(format!("401 Unauthorized; {hint}"))),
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
            CtlMsg::Open(key) => self.open_object(&key),
            CtlMsg::ToggleDiff => self.toggle_diff(),
            CtlMsg::Explain(row) => self.explain_view(row.as_deref()),
            CtlMsg::ToggleValues => self.toggle_values(),
            CtlMsg::Key { press, selection } => self.key(press, selection),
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
        // `:why` and `:timeline` act on the selected row, as their keys do.
        if let Some((key, intent)) = self.queued.take() {
            Box::pin(self.select(&key, intent)).await;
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
    fn key(&mut self, press: Press, selection: Selection) {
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
}
