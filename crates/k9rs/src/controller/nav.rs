//! Controller glue for navigation: history, the command palette, saved and
//! default filters, several namespaces and mixed-kind views.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use k9rs_config::state::{ColumnLayout, StateFile};
use k9rs_core::{Action, ColumnSpec, Gvr, ObjectKey, Scope};
use k9rs_kube::{MetricsSubscription, MetricsTarget, ReflectorManager};
use k9rs_resources::Descriptor;
use k9rs_tui::chrome::Rbac;
use k9rs_tui::palette::PaletteDialog;
use k9rs_tui::{DialogValue, KeyHint};
use kube::api::{Api, ListParams};

use super::gaps::Reopen;
use super::{AppController, Live, PICKER_TOKENS, Special, ViewKind, view_gvr};
use crate::command;
use crate::drill::RowFilter;
use crate::helm_view::{Page, SharedHelm};
use crate::history::{History, Location, Target};
use crate::live::{Store, TaskGuard};
use crate::msg::UiCmd;
use crate::multi::{self, Namespaces, Source, Watch};
use crate::palette::{Palette, Run};

/// The named view that exists without configuration.
const WORKLOADS: [&str; 5] = [
    "deployments",
    "statefulsets",
    "daemonsets",
    "jobs",
    "cronjobs",
];

/// How long a namespace list may take.
const NAMESPACE_TIMEOUT: Duration = Duration::from_secs(2);

/// Namespace names shared with the task that lists them.
pub(super) type NamespaceCache = Arc<Mutex<Vec<String>>>;

/// An open palette: its dialog token and what each entry does.
pub(super) struct OpenPalette {
    pub(super) token: u64,
    runs: Vec<Run>,
}

/// The kinds of a mixed view and their objects.
pub(super) type MixedStores = Vec<(Gvr, Arc<Mutex<Store>>)>;

/// One watch per namespace of `scope`, merged.
pub(super) fn watch(
    mgr: &ReflectorManager,
    gvr: &Gvr,
    scope: &Namespaces,
    metadata: bool,
) -> Watch {
    let subs = scope
        .scopes()
        .iter()
        .map(|s| {
            if metadata {
                mgr.subscribe_metadata(gvr, s)
            } else {
                mgr.subscribe(gvr, s)
            }
        })
        .collect();
    Watch::new(subs)
}

/// The usage polls the rows of `gvr` need in the namespaces of `scope`.
pub(super) fn metrics(
    live: &Live,
    desc: Option<&Descriptor>,
    gvr: &Gvr,
    scope: &Namespaces,
) -> Vec<MetricsSubscription> {
    if !desc.is_some_and(Descriptor::uses_metrics) {
        return Vec::new();
    }
    scope
        .scopes()
        .iter()
        // Nodes are cluster-wide; pods are asked for namespace by namespace,
        // which is all a namespaced user may do.
        .map(|s| match (gvr.resource.as_str(), s) {
            ("nodes", _) => MetricsTarget::Nodes,
            (_, Scope::Namespace(n)) => MetricsTarget::Pods(Some(n.clone())),
            _ => MetricsTarget::Pods(None),
        })
        .map(|target| live.metrics.subscribe(target))
        .collect()
}

/// What was asked of a table and what RBAC let it show.
#[derive(Debug, Clone)]
pub(super) struct Restriction {
    /// The namespaces asked for.
    pub asked: Namespaces,
    /// The namespaces listed.
    pub listed: Namespaces,
    /// Whether everything asked for may be listed.
    pub permitted: bool,
    /// The listed namespaces are a fallback for the asked ones.
    pub limited: bool,
    /// What to tell the user.
    pub message: Option<String>,
}

impl AppController {
    /// The namespace selection commands apply to.
    pub(super) fn active(&self) -> Namespaces {
        if self.multi.is_empty() {
            self.namespace.clone().into()
        } else {
            Namespaces::Many(self.multi.clone())
        }
    }

    /// Set the selection without persisting it.
    pub(super) fn set_active(&mut self, ns: Namespaces) {
        self.namespace = ns.covering();
        self.multi = match ns {
            Namespaces::Many(v) => v,
            Namespaces::One(_) => Vec::new(),
        };
    }

    // -------------------------------------------------------------- history

    fn history(&mut self) -> Option<&mut History> {
        let context = self.live.as_ref()?.context.clone();
        Some(self.histories.entry(context).or_default())
    }

    /// The top view is a place worth returning to: remember it.
    pub(super) fn record(&mut self, target: Target, scope: Namespaces) {
        let loc = Location {
            target,
            scope,
            active: self.active(),
            filter: String::new(),
            selected: None,
        };
        if let Some(top) = self.views.last_mut() {
            top.loc = Some(loc.clone());
        }
        if let Some(h) = self.history() {
            h.record(loc);
        }
    }

    /// The filter and cursor of the top view, as the UI reports them.
    pub(super) fn snapshot(&mut self, filter: String, selected: Option<ObjectKey>) {
        let Some(loc) = self.views.last_mut().and_then(|v| v.loc.as_mut()) else {
            return;
        };
        loc.filter = filter;
        loc.selected = selected.map(|k| (k.namespace, k.name));
        let loc = loc.clone();
        if let Some(h) = self.history() {
            h.update(&loc);
        }
    }

    /// Views were closed: history follows to the one now showing.
    pub(super) fn closed_views(&mut self) {
        let Some(loc) = self.views.last().and_then(|v| v.loc.clone()) else {
            return;
        };
        if let Some(h) = self.history() {
            h.returned(loc);
        }
    }

    pub(super) async fn history_back(&mut self) {
        let on_place = self.views.last().is_some_and(|v| v.loc.is_some());
        let Some(h) = self.history() else { return };
        // From a view that is not in the history (YAML, logs) go to the
        // current entry first.
        let loc = if on_place {
            h.back()
        } else {
            h.current().cloned()
        };
        match loc {
            Some(loc) => self.go(loc).await,
            None => self.act(Action::Status("no earlier view".into())),
        }
    }

    /// `-`: the view shown before this one (k9s "last view").
    pub(super) async fn history_last(&mut self) {
        let on_place = self.views.last().is_some_and(|v| v.loc.is_some());
        let Some(h) = self.history() else { return };
        let loc = if on_place {
            h.last()
        } else {
            h.current().cloned()
        };
        match loc {
            Some(loc) => self.go(loc).await,
            None => self.act(Action::Status("no previous view".into())),
        }
    }

    pub(super) async fn history_forward(&mut self) {
        match self.history().and_then(History::forward) {
            Some(loc) => self.go(loc).await,
            None => self.act(Action::Status("no later view".into())),
        }
    }

    pub(super) async fn history_jump(&mut self, index: usize) {
        if let Some(loc) = self.history().and_then(|h| h.jump(index)) {
            self.go(loc).await;
        }
    }

    /// Show `loc`: close the views above it if it is on the stack (keeping its
    /// cursor), else open it again.
    pub(super) async fn go(&mut self, loc: Location) {
        if self.live.is_none() {
            return;
        }
        self.use_active(loc.active.clone());
        let found = self
            .views
            .iter()
            .rposition(|v| v.loc.as_ref().is_some_and(|l| l.same_place(&loc)));
        if let Some(i) = found {
            while self.views.len() > i + 1 {
                self.views.pop();
                self.ui(UiCmd::PopView);
            }
            self.send_header(Rbac::Unknown);
            return;
        }
        match loc.target.clone() {
            Target::Table {
                gvr,
                rows,
                containers_of,
            } => {
                self.restore = Some((loc.filter.clone(), loc.selected.clone()));
                self.open_table(gvr, loc.scope.clone(), rows, containers_of, None);
            }
            Target::Mixed { title, kinds } => {
                self.restore = Some((loc.filter.clone(), loc.selected.clone()));
                self.open_mixed_again(title, kinds, loc.scope.clone()).await;
            }
            Target::Command(c) => Box::pin(self.command(&c)).await,
            Target::Object {
                gvr,
                namespace,
                name,
                view,
            } => Box::pin(self.reopen_object(gvr, namespace, name, view)).await,
            Target::HelmHistory(id) => {
                let scope = Scope::Namespace(id.namespace.clone());
                self.open_helm_table(Page::History(id), scope, SharedHelm::default())
                    .await;
            }
            Target::HelmPage { meta, page } => {
                Box::pin(self.show_helm_page(SharedHelm::default(), meta, page)).await;
            }
            Target::Diff(cmd) => self.open_diff(cmd),
        }
    }

    /// `:history`.
    pub(super) fn push_history(&mut self) {
        let Some(h) = self.history() else {
            self.err("not connected");
            return;
        };
        let current = h.position();
        let rows = h
            .entries()
            .iter()
            .enumerate()
            .rev()
            .map(|(i, l)| {
                let n = format!("{:02}", i + 1);
                let mark = if i == current { "*" } else { "" };
                let selected = l.selected.as_ref().map(|(_, n)| n.clone());
                (
                    i.to_string(),
                    vec![
                        format!("{n}{mark}"),
                        l.title(),
                        l.filter.clone(),
                        selected.unwrap_or_default(),
                    ],
                )
            })
            .collect();
        let cols = ["#", "VIEW", "FILTER", "SELECTED"]
            .map(ColumnSpec::text)
            .to_vec();
        self.push_static("history", Special::History, cols, rows);
    }

    // -------------------------------------------------------------- filters

    /// Tell the UI how to open the next table of `kind`: with the restored or
    /// configured filter and cursor, and which filters are saved.
    pub(super) fn prepare_table(&mut self, kind: &str, explicit: bool) {
        let restored = self.restore.take();
        let (filter, selected) = restored.clone().unwrap_or_default();
        let default = (restored.is_none() && !explicit)
            .then(|| self.cfg.default_filters.get(kind).cloned())
            .flatten();
        let is_default = default.is_some();
        self.ui(UiCmd::PrepareTable {
            filter: default.unwrap_or(filter),
            is_default,
            selected,
            saved: self.saved_filters(kind),
            hide_completed: self.hides_completed(kind),
            columns: self.saved_columns(kind),
        });
    }

    fn saved_columns(&self, resource: &str) -> Option<ColumnLayout> {
        let path = self.cfg.state_path.as_deref()?;
        StateFile::load(path).ok()?.columns.remove(resource)
    }

    /// Remember the columns chosen for the resource.
    pub(super) fn save_columns(&mut self, resource: String, layout: Option<ColumnLayout>) {
        let Some(path) = self.cfg.state_path.clone() else {
            return self.err("no state file to save the columns in");
        };
        let saved = StateFile::update(&path, |st| {
            match layout {
                Some(layout) => st.columns.insert(resource, layout),
                None => st.columns.remove(&resource),
            };
        });
        if let Err(e) = saved {
            self.err(format!("cannot save the columns: {e}"));
        }
    }

    fn hides_completed(&self, resource: &str) -> bool {
        self.cfg
            .state_path
            .as_deref()
            .and_then(|p| StateFile::load(p).ok())
            .is_some_and(|s| s.hide_completed.contains(resource))
    }

    /// Remember `shift-h` for the resource.
    pub(super) fn save_hide_completed(&mut self, resource: String, hide: bool) {
        let Some(path) = self.cfg.state_path.clone() else {
            return;
        };
        let saved = StateFile::update(&path, |st| {
            if hide {
                st.hide_completed.insert(resource);
            } else {
                st.hide_completed.remove(&resource);
            }
        });
        if let Err(e) = saved {
            self.err(format!("cannot save the hidden rows setting: {e}"));
        }
    }

    fn saved_filters(&self, kind: &str) -> Vec<String> {
        self.cfg
            .state_path
            .as_deref()
            .and_then(|p| StateFile::load(p).ok())
            .and_then(|mut s| s.filters.remove(kind))
            .unwrap_or_default()
    }

    /// `ctrl-s` in the filter prompt.
    pub(super) fn save_filter(&mut self, text: &str) {
        let Some(top) = self.views.last() else { return };
        let kind = match top.loc.as_ref().map(|l| &l.target) {
            Some(Target::Mixed { title, .. }) => title.clone(),
            _ if top.containers_of.is_some() => "containers".to_owned(),
            _ => top.gvr.resource.clone(),
        };
        let Some(path) = self.cfg.state_path.clone() else {
            self.err("no state file to save filters in");
            return;
        };
        if text.is_empty() {
            return;
        }
        let mut list = Vec::new();
        let saved = StateFile::update(&path, |st| {
            let entry = st.filters.entry(kind.clone()).or_default();
            entry.retain(|f| f != text);
            entry.push(text.to_owned());
            list.clone_from(entry);
        });
        match saved {
            Ok(()) => {
                self.ui(UiCmd::SavedFilters(list));
                self.act(Action::Status(format!("saved filter {text:?} for {kind}")));
            }
            Err(e) => self.err(format!("cannot save filter: {e}")),
        }
    }

    // ---------------------------------------------------------- mixed kinds

    /// The kinds of the named view `name` (`workloads`, or one of `views:`).
    fn view_kinds(&self, name: &str) -> Option<Vec<String>> {
        self.cfg
            .views
            .get(name)
            .cloned()
            .or_else(|| (name == "workloads").then(|| WORKLOADS.map(str::to_owned).to_vec()))
    }

    pub(super) fn view_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.cfg.views.keys().cloned().collect();
        if !self.cfg.views.contains_key("workloads") {
            names.push("workloads".to_owned());
        }
        names
    }

    /// Is `resource` a list or a view name? Then open it and return `true`.
    pub(super) async fn open_kinds(
        &mut self,
        resource: &str,
        ns: Option<crate::command::NsArg>,
        text_filter: Option<String>,
    ) -> bool {
        let (title, names) = if resource.contains(',') {
            let names: Vec<String> = resource
                .split(',')
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
                .collect();
            (names.join(","), names)
        } else if self.live.is_some()
            && self.resolve(resource).is_none()
            && let Some(names) = self.view_kinds(resource)
        {
            (resource.to_owned(), names)
        } else {
            return false;
        };
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return true;
        }
        let mut kinds: Vec<Gvr> = Vec::new();
        for name in &names {
            let Some(gvr) = self.resolve(name) else {
                self.err(format!("unknown resource {name:?} (try :aliases)"));
                return true;
            };
            if !kinds.contains(&gvr) {
                kinds.push(gvr);
            }
        }
        let scope = ns.map_or_else(|| self.active(), Namespaces::from);
        self.open_mixed(title, kinds, scope, text_filter).await;
        true
    }

    pub(super) async fn open_mixed_again(
        &mut self,
        title: String,
        kinds: Vec<Gvr>,
        scope: Namespaces,
    ) {
        self.open_mixed(title, kinds, scope, None).await;
    }

    async fn open_mixed(
        &mut self,
        title: String,
        kinds: Vec<Gvr>,
        scope: Namespaces,
        text_filter: Option<String>,
    ) {
        self.prepare_table(&title, text_filter.is_some());
        let reopen = Reopen::Mixed {
            title: title.clone(),
            kinds: kinds.clone(),
        };
        let limits = self.limits(&kinds, scope.clone(), reopen).await;
        let Some(live) = &self.live else { return };
        let id = self.next_id;
        self.next_id += 1;
        let vg = view_gvr(id, &Gvr::new("k9rs.local", "v1", "mixed"));
        let mgr = live.session.reflectors();
        let mut stores = Vec::new();
        let sources: Vec<Source> = kinds
            .iter()
            .filter_map(|gvr| Some((gvr, limits.listed(gvr)?)))
            .map(|(gvr, listed)| {
                let desc = self.descriptor(gvr);
                let namespaces = if self.namespaced(gvr) {
                    listed.clone()
                } else {
                    Scope::Cluster.into()
                };
                let store = Arc::new(Mutex::new(Store::new()));
                stores.push((gvr.clone(), store.clone()));
                Source {
                    metrics: metrics(live, desc.as_deref(), gvr, &namespaces),
                    gvr: gvr.clone(),
                    kind: live
                        .discovery
                        .get(gvr)
                        .map_or_else(|| gvr.resource.clone(), |i| i.kind.clone()),
                    watch: watch(
                        mgr,
                        gvr,
                        &namespaces,
                        !multi::needs_objects(desc.as_deref()),
                    ),
                    desc,
                    store,
                }
            })
            .collect();
        let task = tokio::spawn(multi::run_mixed(vg.clone(), sources, self.actions.clone()));
        let mut view = super::extras::blank(ViewKind::Table, vg.clone());
        view.special = Special::Mixed;
        view.mixed = stores;
        view.task = Some(TaskGuard(task));
        view.limits = Some(limits.clone());
        self.views.push(view);
        let shown = match &scope {
            Namespaces::One(Scope::Namespace(_)) | Namespaces::Many(_) => {
                format!("{title}({})", scope.label())
            }
            Namespaces::One(_) => title.clone(),
        };
        self.ui(UiCmd::PushTable {
            gvr: vg,
            title: limits.title(shown),
        });
        if let Some(f) = text_filter {
            self.ui(UiCmd::SetFilter(f));
        }
        self.send_header(Rbac::Unknown);
        if let Some(ctx) = self.view_ctx() {
            let keys = self.svc.override_keys(&ctx);
            if !keys.is_empty() {
                let view = ctx.view_gvr.clone();
                self.ui(UiCmd::Overrides { view, keys });
            }
            self.svc.refresh_hints(ctx);
        }
        self.record(Target::Mixed { title, kinds }, scope);
    }

    // -------------------------------------------------------------- palette

    /// List the namespaces in the background for the next palette.
    pub(super) fn refresh_namespaces(&self) {
        let Some(live) = &self.live else { return };
        let cache = live.namespaces.clone();
        let api: Api<k8s_openapi::api::core::v1::Namespace> =
            Api::all(live.session.client().clone());
        tokio::spawn(async move {
            let params = ListParams::default();
            let listed = tokio::time::timeout(NAMESPACE_TIMEOUT, api.list_metadata(&params)).await;
            if let Ok(Ok(list)) = listed {
                let names = list.items.into_iter().filter_map(|n| n.metadata.name);
                *cache.lock().unwrap_or_else(PoisonError::into_inner) = names.collect();
            }
        });
    }

    /// The namespaces last listed; if there are none (not allowed, or not
    /// answered yet) the ones already known.
    fn namespace_names(&self) -> Vec<String> {
        let cached = self.live.as_ref().map(|l| {
            l.namespaces
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        });
        self.refresh_namespaces();
        cached
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| self.favorites.keys())
    }

    /// `ctrl-p`: `hints` are the footer keys of the current view.
    pub(super) async fn open_palette(&mut self, hints: &[KeyHint]) {
        let namespaces = self.namespace_names();
        let mut p = Palette::default();
        let recent = &self.recent;
        p.add_actions(recent, hints);
        if let Some(live) = &self.live {
            for (gvr, info) in live.discovery.iter().filter(|(_, i)| i.preferred) {
                p.add(
                    recent,
                    "resource",
                    gvr.resource.clone(),
                    info.short_names.join(","),
                    "",
                    Run::Command(gvr.to_string()),
                );
            }
        }
        for name in self.view_names() {
            let run = Run::Command(name.clone());
            p.add(recent, "view", name, "", "", run);
        }
        for c in self.cfg.kubeconfigs.contexts() {
            let run = Run::Command(format!("ctx {}", c.name));
            p.add(recent, "context", c.name, "", "", run);
        }
        for ns in std::iter::once("all".to_owned()).chain(namespaces) {
            let run = Run::Command(format!("ns {ns}"));
            p.add(recent, "namespace", ns, "", "", run);
        }
        for c in command::COMMANDS.iter().filter(|c| c.everywhere) {
            let name = c.name();
            let run = if c.needs_args {
                Run::Prompt(format!("{name} "))
            } else {
                Run::Command(name.into())
            };
            p.add(recent, "command", name, c.help, format!("<:{name}>"), run);
        }
        for (name, target) in &self.cfg.aliases {
            let run = Run::Command(name.clone());
            p.add(recent, "alias", name.clone(), target.clone(), "", run);
        }
        // `$NAME` and friends need a selection, which the key itself provides.
        for h in self.cfg.hotkeys.iter().filter(|h| !h.command.contains('$')) {
            let run = Run::Command(h.command.clone());
            let key = format!("<{}>", h.short_cut.to_lowercase());
            p.add(
                recent,
                "hotkey",
                h.name.clone(),
                h.description.clone(),
                key,
                run,
            );
        }
        if let Some(h) = self
            .live
            .as_ref()
            .and_then(|l| self.histories.get(&l.context))
        {
            for (i, loc) in h.entries().iter().enumerate().rev() {
                p.add(
                    recent,
                    "history",
                    loc.title(),
                    &loc.filter,
                    "",
                    Run::History(i),
                );
            }
        }
        let (items, runs) = p.split();
        let token = PICKER_TOKENS + self.next_id;
        self.next_id += 1;
        self.palette = Some(OpenPalette { token, runs });
        self.ui(UiCmd::Dialog {
            token,
            dialog: Box::new(PaletteDialog::new(items)),
        });
    }

    pub(super) async fn palette_answer(
        &mut self,
        palette: OpenPalette,
        value: Option<DialogValue>,
    ) {
        let Some(DialogValue::Picked(i)) = value else {
            return;
        };
        let Some(run) = palette.runs.into_iter().nth(i) else {
            return;
        };
        if !matches!(run, Run::History(_)) {
            self.recent.used(run.clone());
        }
        match run {
            Run::Command(c) => self.command(&c).await,
            Run::Key(k) => self.ui(UiCmd::Replay(k)),
            Run::Prompt(text) => self.ui(UiCmd::OpenPrompt(text)),
            Run::History(i) => self.history_jump(i).await,
        }
    }

    /// Several rows of the namespaces table were marked: list all of them.
    pub(super) async fn pick_namespaces(&mut self, names: Vec<String>) {
        self.use_active(crate::command::NsArg::parse(&names.join(",")).into());
        self.views.clear();
        self.ui(UiCmd::ResetAll);
        self.open_alias("pods", None, None, None, None).await;
    }

    /// The `RowFilter` a view was opened with.
    pub(super) fn row_filter(&self, view: &Gvr) -> RowFilter {
        self.filters.get(view).cloned().unwrap_or_default()
    }
}
