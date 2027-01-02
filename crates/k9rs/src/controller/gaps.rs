//! Controller glue for the events tab, `:warnings`, the read-only switch,
//! limited RBAC and kubeconfig reloading.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use futures::future::join_all;
use k9rs_core::{Action, ColumnSpec, Gvr, Scope};
use k9rs_kube::{AccessCache, ConnectOptions, Kubeconfigs, TerminalGate};
use k9rs_tui::ConfirmDialog;
use k9rs_tui::chrome::Rbac;
use serde_json::Value;

use super::fetches::Slot;
use super::nav::Restriction;
use super::{AppController, PICKER_TOKENS, Special, ViewKind, ViewState, view_gvr};
use crate::actions::ViewCtx;
use crate::command::ReadOnlyArg;
use crate::history::Target;
use crate::live::{Store, TaskGuard};
use crate::msg::{CtlMsg, UiCmd};
use crate::multi::Namespaces;
use crate::signals;
use crate::{degraded, events_tab, kubeconfig_watch};

/// Do not ask for credentials again sooner than this.
const REAUTH_PAUSE: Duration = Duration::from_secs(30);

/// How to open a view again once its permissions changed.
#[derive(Clone)]
pub(super) enum Reopen {
    Mixed {
        title: String,
        kinds: Vec<Gvr>,
    },
    Xray {
        root: Gvr,
        only: Option<(Option<String>, String)>,
    },
    Helm {
        page: crate::helm_view::Page,
        data: crate::helm_view::SharedHelm,
    },
    Pulses,
    Capacity,
}

/// What RBAC lets a view made of several kinds show.
#[derive(Clone)]
pub(super) struct Limits {
    /// The namespaces asked for.
    pub asked: Namespaces,
    /// Per kind, the namespaces it may be listed in (`None`: none of those).
    kinds: Vec<(Gvr, Option<Namespaces>)>,
    /// What to tell the user, when something is left out.
    pub note: Option<String>,
    pub reopen: Reopen,
    /// A mixed table with the `EV` column.
    pub marked: bool,
}

impl Limits {
    /// The namespaces `gvr` may be listed in.
    pub fn listed(&self, gvr: &Gvr) -> Option<&Namespaces> {
        self.kinds
            .iter()
            .find(|(g, _)| g == gvr)
            .and_then(|(_, n)| n.as_ref())
    }

    /// Is anything left out?
    pub fn limited(&self) -> bool {
        self.note.is_some()
    }

    /// `title`, marked if the view shows less than was asked for.
    pub fn title(&self, title: String) -> String {
        if self.limited() {
            format!("{title} {}", degraded::TITLE_MARK)
        } else {
            title
        }
    }
}

/// Asks what may be listed, apart from the controller.
struct AccessProbe {
    access: Arc<AccessCache>,
    default: String,
    favorites: Vec<String>,
}

impl AccessProbe {
    async fn restriction(&self, gvr: &Gvr, namespaced: bool, asked: Namespaces) -> Restriction {
        let access = &self.access;
        let resource = gvr.resource.clone();
        let mut r = Restriction {
            listed: asked.clone(),
            asked,
            permitted: true,
            limited: false,
            message: None,
        };
        if !namespaced {
            r.permitted = degraded::may_list(access, gvr, None).await;
            if !r.permitted {
                let hint = if resource == "namespaces" {
                    "; switch with :ns <name>"
                } else {
                    ""
                };
                r.message = Some(format!("RBAC: you may not list {resource}{hint}"));
            }
            return r;
        }
        match r.asked.covering() {
            Scope::Namespace(n) => {
                r.permitted = degraded::may_list(access, gvr, Some(&n)).await;
                if !r.permitted {
                    r.message = Some(format!("RBAC: you may not list {resource} in {n}"));
                }
            }
            _ if degraded::may_list(access, gvr, None).await => {}
            _ => {
                r.permitted = false;
                let tried = degraded::candidates(&r.asked, &self.default, &self.favorites);
                let allowed = degraded::listable(access, gvr, &tried).await;
                if let Some(fallback) = degraded::selection(allowed.clone()) {
                    r.limited = true;
                    r.message = Some(degraded::fallback_message(&resource, &allowed));
                    r.listed = fallback;
                } else {
                    r.message = Some(degraded::forbidden_message(&resource, &tried));
                }
            }
        }
        r
    }
}

impl AppController {
    // ----------------------------------------------------------- events tab

    /// Open the events of `obj` (of the resource `gvr`).
    pub(super) fn open_events(&mut self, gvr: &Gvr, obj: &Value) {
        let Some(live) = &self.live else { return };
        let kind = live
            .discovery
            .get(gvr)
            .map(|i| i.kind.clone())
            .unwrap_or_default();
        let name = obj
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (namespace, selector) = events_tab::selector(&kind, obj);
        let sub = k9rs_kube::watch_events(
            live.session.client().clone(),
            namespace.as_deref(),
            &selector,
        );
        let id = self.next_id;
        self.next_id += 1;
        let real = events_tab::events_gvr();
        let vg = view_gvr(id, &real);
        let store: Arc<Mutex<Store>> = Arc::default();
        let view = ViewState {
            scope_ns: namespace,
            special: Special::Events,
            gvr: real,
            store: Arc::clone(&store),
            ..super::extras::blank(ViewKind::Table, vg.clone())
        };
        self.ui(UiCmd::PrepareSort {
            column: events_tab::SORT_COLUMN.into(),
            newest_first: true,
        });
        let title = format!("events({name})");
        self.push_view(
            view,
            UiCmd::PushTable {
                gvr: vg.clone(),
                title,
            },
        );
        let task = tokio::spawn(events_tab::run(vg, sub, store, self.actions.clone()));
        self.set_task(TaskGuard(task));
    }

    // ------------------------------------------------------------- warnings

    /// The `:warnings` view.
    pub(super) fn push_warnings(&mut self) {
        if self.problems.is_empty() {
            self.act(Action::Status("no config warnings".into()));
            return;
        }
        let number = |n: Option<u32>| n.map_or_else(String::new, |n| n.to_string());
        let rows = self
            .problems
            .iter()
            .enumerate()
            .map(|(i, p)| {
                (
                    format!("{i:04}"),
                    vec![
                        p.file.clone(),
                        number(p.line),
                        number(p.column),
                        p.message.clone(),
                    ],
                )
            })
            .collect();
        let cols = ["FILE", "LINE", "COL", "MESSAGE"]
            .map(ColumnSpec::text)
            .to_vec();
        self.push_static("warnings", Special::Warnings, cols, rows);
    }

    /// Enter on a `:warnings` row: the problem in its place in the file.
    pub(super) fn open_problem(&mut self, row: &str) {
        let Some(problem) = row.parse().ok().and_then(|i: usize| self.problems.get(i)) else {
            return;
        };
        let text = problem.snippet().unwrap_or_else(|| problem.summary());
        self.push_text("warning", text);
    }

    // ------------------------------------------------------------ read-only

    // Read-only mode has this one owner. Precedence: `--readonly`, then the
    // context's `readOnly`, then the global one, then `:readonly`, which can
    // add the restriction but not lift a configured one.

    /// What forbids switching writes on, if anything does.
    fn read_only_lock(&self) -> Option<&'static str> {
        if self.cfg.cli_read_only {
            return Some("k9rs was started with --readonly");
        }
        let configured = self.context_read_only.unwrap_or(self.cfg.state.read_only);
        (configured && !self.cfg.allow_read_only_override)
            .then_some("the configuration sets readOnly: true")
    }

    /// The mode a freshly connected context starts in.
    pub(super) fn apply_context_read_only(&mut self, context: Option<bool>) {
        self.context_read_only = context;
        let on = self.configured_read_only(context, self.cfg.state.read_only);
        self.switch_read_only(on);
    }

    fn configured_read_only(&self, context: Option<bool>, global: bool) -> bool {
        k9rs_config::read_only_mode(self.cfg.cli_read_only, context, global)
    }

    /// Apply a re-read configuration (`global` is the old `readOnly`). Only a
    /// change of what is configured switches the mode: a `:readonly` typed
    /// since stays.
    pub(super) fn reload_read_only(&mut self, global: bool, context: Option<bool>) {
        let before = self.configured_read_only(self.context_read_only, global);
        let after = self.configured_read_only(context, self.cfg.state.read_only);
        self.context_read_only = context;
        if before != after && after != self.state.read_only {
            self.set_read_only(after);
        } else if !self.state.read_only && self.read_only_lock().is_some() {
            // Leave to lift it was taken back.
            self.set_read_only(true);
        }
    }

    /// The one place the mode changes: connect, reload and `:readonly`.
    fn switch_read_only(&mut self, on: bool) {
        self.svc.read_only_gate().store(on, Ordering::SeqCst);
        // A half-answered action dialog must not survive switching writes off.
        if on {
            self.svc.reset();
        }
        self.state.read_only = on;
        self.ui(UiCmd::ReadOnly(on));
    }

    /// `:readonly [on|off]`.
    pub(super) fn read_only_command(&mut self, arg: ReadOnlyArg) {
        let on = match arg {
            ReadOnlyArg::On => true,
            ReadOnlyArg::Off => false,
            ReadOnlyArg::Toggle => !self.state.read_only,
        };
        if on == self.state.read_only {
            let state = if on { "already" } else { "not" };
            self.act(Action::Status(format!("{state} read-only")));
        } else if on {
            self.set_read_only(true);
        } else if let Some(why) = self.read_only_lock() {
            self.err(format!("{why}, so it cannot be switched off here"));
        } else {
            let token = PICKER_TOKENS + self.next_id;
            self.next_id += 1;
            self.read_only_confirm = Some(token);
            let context = self
                .live
                .as_ref()
                .map_or_else(String::new, |l| l.context.clone());
            self.ui(UiCmd::Dialog {
                token,
                dialog: Box::new(ConfirmDialog::new(
                    "Turn read-only mode off?",
                    vec![format!("Actions will be able to change {context}.")],
                )),
            });
        }
    }

    /// Switch the mode and refresh what depends on it.
    pub(super) fn set_read_only(&mut self, on: bool) {
        self.switch_read_only(on);
        self.send_header(Rbac::Unknown);
        if let Some(ctx) = self.view_ctx() {
            let view = ctx.view_gvr.clone();
            let keys = self.svc.override_keys(&ctx);
            self.ui(UiCmd::Overrides { view, keys });
            self.svc.refresh_hints(ctx);
        }
        self.act(Action::Status(
            if on {
                "read-only mode on"
            } else {
                "read-only mode off"
            }
            .into(),
        ));
    }

    // --------------------------------------------------------- limited RBAC

    /// Ask what RBAC lets `kinds` show when `asked` is asked for, then run
    /// `then` with the answers: at once if they are cached, else when a task
    /// has them, unless the user has moved on by then. What was set up for the
    /// view to be opened goes with it.
    pub(super) fn with_access(
        &mut self,
        kinds: &[Gvr],
        asked: Namespaces,
        then: impl FnOnce(&mut Self, Vec<Restriction>) + Send + 'static,
    ) {
        let restore = self.restore.take();
        let restriction = self.restriction.take();
        let replace = std::mem::take(&mut self.replacing_next);
        let rerun = self.rerun.take();
        let Some(probe) = self.access_probe() else {
            return;
        };
        let kinds: Vec<(Gvr, bool)> = kinds
            .iter()
            .map(|g| (g.clone(), self.namespaced(g)))
            .collect();
        let mut get = Box::pin(async move {
            join_all(
                kinds
                    .iter()
                    .map(|(g, namespaced)| probe.restriction(g, *namespaced, asked.clone())),
            )
            .await
        });
        let open = move |c: &mut Self, found| {
            c.restore = restore;
            c.restriction = restriction;
            if replace {
                c.replace_top();
            }
            let depth = c.views.len();
            then(c, found);
            c.restore = None;
            if let Some(line) = rerun
                && c.views.len() > depth
            {
                let scope = c.active();
                c.record(Target::Command(line), scope);
            }
        };
        match (&mut get).now_or_never() {
            Some(found) => open(self, found),
            None => self.fetch(get, move |c, found| Box::pin(async move { open(c, found) })),
        }
    }

    /// Run `then` with what can be shown of `gvr` when `listed` was asked for:
    /// the same, or the namespaces RBAC allows, with an explanation.
    pub(super) fn restrict_then(
        &mut self,
        gvr: Gvr,
        listed: Namespaces,
        then: impl FnOnce(&mut Self, Namespaces) + Send + 'static,
    ) {
        self.with_access(std::slice::from_ref(&gvr), listed, move |c, found| {
            if let Some(found) = found.into_iter().next() {
                let listed = c.restricted(found);
                then(c, listed);
            }
        });
    }

    /// Tell the user about `found` and keep it for the table about to open.
    fn restricted(&mut self, found: Restriction) -> Namespaces {
        if let Some(message) = &found.message {
            self.err(message.clone());
        }
        let listed = found.listed.clone();
        self.restriction = Some(found);
        listed
    }

    /// What asking about permissions needs, so that a task can do it.
    fn access_probe(&self) -> Option<AccessProbe> {
        let live = self.live.as_ref()?;
        Some(AccessProbe {
            access: live.access.clone(),
            default: live.session.default_namespace().to_owned(),
            favorites: self.favorites.keys(),
        })
    }

    /// Run `then` with what may be shown of `kinds` when `asked` was asked
    /// for, telling the user what is left out.
    pub(super) fn limits_then(
        &mut self,
        kinds: Vec<Gvr>,
        asked: Namespaces,
        reopen: Reopen,
        then: impl FnOnce(&mut Self, Limits) + Send + 'static,
    ) {
        let wanted = kinds.clone();
        self.with_access(&wanted, asked.clone(), move |c, found| {
            let found = found.into_iter().map(Some).collect();
            let limits = c.limits_from(&kinds, found, asked, reopen);
            then(c, limits);
        });
    }

    /// [`Self::limits_then`] from what was found out about each kind.
    pub(super) fn limits_from(
        &self,
        kinds: &[Gvr],
        found: Vec<Option<Restriction>>,
        asked: Namespaces,
        reopen: Reopen,
    ) -> Limits {
        let (mut hidden, mut narrowed) = (Vec::new(), Vec::new());
        let kinds: Vec<(Gvr, Option<Namespaces>)> = kinds
            .iter()
            .zip(found)
            .map(|(gvr, found)| {
                let listed = match found {
                    Some(r) if r.limited => {
                        narrowed.push(format!("{} ({})", gvr.resource, r.listed.label()));
                        Some(r.listed)
                    }
                    Some(r) if !r.permitted => {
                        hidden.push(gvr.resource.clone());
                        None
                    }
                    Some(r) => Some(r.listed),
                    None => Some(asked.clone()),
                };
                (gvr.clone(), listed)
            })
            .collect();
        let note = degraded::partial_message(&hidden, &narrowed);
        if let Some(note) = &note {
            self.err(note.clone());
        }
        Limits {
            marked: false,
            asked,
            kinds,
            note,
            reopen,
        }
    }

    /// Ask whether the top view, if it shows less than asked for, still has to;
    /// it is opened again if RBAC now says otherwise.
    pub(super) fn recheck_limits(&mut self) {
        let Some(before) = self.views.last().and_then(|v| v.limits.clone()) else {
            return;
        };
        if !before.limited() {
            return;
        }
        let Some(probe) = self.access_probe() else {
            return;
        };
        let kinds: Vec<(Gvr, bool)> = before
            .kinds
            .iter()
            .map(|(g, _)| (g.clone(), self.namespaced(g)))
            .collect();
        let asked = before.asked.clone();
        let get = async move {
            join_all(
                kinds
                    .iter()
                    .map(|(g, namespaced)| probe.restriction(g, *namespaced, asked.clone())),
            )
            .await
        };
        self.recheck(get, move |c, found| {
            Box::pin(async move { c.apply_limits(before, found) })
        });
    }

    fn apply_limits(&mut self, before: Limits, found: Vec<Restriction>) {
        let kinds: Vec<Gvr> = before.kinds.iter().map(|(g, _)| g.clone()).collect();
        let found = found.into_iter().map(Some).collect();
        let now = self.limits_from(&kinds, found, before.asked.clone(), before.reopen.clone());
        if now.kinds == before.kinds {
            return;
        }
        // The answers are cached by now, so the view is swapped at once.
        self.replacing_next = true;
        match before.reopen {
            Reopen::Mixed { title, kinds } => {
                self.open_mixed_again(title, kinds, before.asked);
            }
            Reopen::Xray { root, only } => self.push_xray(root, before.asked, only),
            Reopen::Helm { page, data } => {
                self.open_helm_table(page, before.asked, data);
            }
            Reopen::Pulses => self.open_pulses_in(before.asked),
            Reopen::Capacity => self.open_capacity_in(before.asked),
        }
        self.act(Action::Status("your permissions changed".into()));
    }

    /// RBAC objects changed (or may have): bring the key hints, the badge and a
    /// degraded table up to date. The server is asked in the background.
    pub(super) fn on_permissions_changed(&mut self) {
        let home = self.current_pane();
        for id in self.other_panes() {
            self.switch_pane(id);
            self.refresh_permissions();
        }
        self.switch_pane(home);
        self.refresh_permissions();
        // The others may have set the header's badge.
        if !self.other_panes().is_empty() {
            self.focus_header();
        }
    }

    fn refresh_permissions(&mut self) {
        self.recheck_limits();
        let Some(ctx) = self.view_ctx() else { return };
        let Some(top) = self.views.last() else { return };
        let (view, gvr) = (top.view_gvr.clone(), top.gvr.clone());
        if let Some(before) = self.restrictions.get(&view).cloned()
            && let Some(probe) = self.access_probe()
        {
            let namespaced = self.namespaced(&gvr);
            let (asked, kind) = (before.asked.clone(), gvr.clone());
            let get = async move { probe.restriction(&kind, namespaced, asked).await };
            self.recheck(get, move |c, now| {
                Box::pin(async move { c.apply_restriction(view, gvr, before, now, ctx) })
            });
            return;
        }
        self.refresh_badge(&gvr, ctx);
    }

    fn apply_restriction(
        &mut self,
        view: Gvr,
        gvr: Gvr,
        before: Restriction,
        now: Restriction,
        ctx: ViewCtx,
    ) {
        if now.listed == before.listed && now.permitted == before.permitted {
            self.refresh_badge(&gvr, ctx);
            return;
        }
        let filter = self.row_filter(&view);
        self.restrictions.remove(&view);
        self.replace_top();
        let listed = self.restricted(now);
        self.open_table(gvr, listed, filter, None, None);
        self.act(Action::Status("your permissions changed".into()));
    }

    /// Bring the badge and the key hints of the top view up to date.
    fn refresh_badge(&self, gvr: &Gvr, ctx: ViewCtx) {
        if let Some(listed) = self.top_listed() {
            self.check_rbac(gvr, &listed);
        }
        self.svc.refresh_hints(ctx);
    }

    /// The namespaces the top table lists.
    pub(super) fn top_listed(&self) -> Option<Namespaces> {
        let top = self.views.last()?;
        self.restrictions
            .get(&top.view_gvr)
            .map(|r| r.listed.clone())
            .or_else(|| top.loc.as_ref().map(|l| l.scope.clone()))
    }

    // ----------------------------------------------------------- kubeconfig

    /// Tell the controller when the kubeconfig files change.
    pub fn watch_kubeconfigs(&mut self, tx: tokio::sync::mpsc::UnboundedSender<CtlMsg>) {
        self.watch_tx = Some(tx.clone());
        let inputs = self.cfg.kubeconfigs.inputs();
        let changed = move || tx.send(CtlMsg::KubeconfigChanged).is_ok();
        match kubeconfig_watch::watch(inputs, kubeconfig_watch::DEBOUNCE, changed) {
            Ok(w) => self.kubeconfig_watcher = Some(w),
            Err(e) => tracing::warn!(error = %e, "kubeconfig changes will not be noticed"),
        }
    }

    /// Connection settings of `context` (`None`: the current one), with the
    /// terminal for credential plugins, the context's `proxy.address`, and
    /// the TLS workarounds of the command line and of the context.
    ///
    /// # Errors
    /// The proxy address is not usable: connecting without it could reach the
    /// cluster a way the user ruled out.
    pub(super) fn connect_options(&self, context: Option<&str>) -> Result<ConnectOptions, String> {
        let suspend = self.svc.suspender();
        let gate: TerminalGate = Arc::new(move |job| {
            // Ctrl-C at the prompt must bring the user back, whatever the
            // plugin makes of it.
            suspend.run(Box::new(move || signals::run_interruptible(job)))
        });
        let kubeconfigs = &self.cfg.kubeconfigs;
        let name = context.or_else(|| kubeconfigs.current_context());
        let found = self
            .cfg
            .config_dir
            .as_deref()
            .zip(name.and_then(|n| kubeconfigs.context(n).map(|c| (n, c.cluster))));
        let proxy_url = found
            .as_ref()
            .map(|(dir, (name, cluster))| crate::user_config::proxy_url(dir, cluster, name))
            .transpose()?
            .flatten();
        let tls = found.map_or(self.cfg.connect.tls, |(dir, (name, cluster))| {
            let context = crate::user_config::tls_options(dir, &cluster, name);
            self.cfg.connect.tls.union(context)
        });
        Ok(ConnectOptions {
            terminal: Some(gate),
            proxy_url,
            tls,
            ..self.cfg.connect.clone()
        })
    }

    /// Read the kubeconfigs again and act on what changed.
    pub(super) fn reload_kubeconfigs(&mut self) {
        match self.cfg.kubeconfigs.reload() {
            Ok(new) => self.adopt_kubeconfigs(new),
            Err(e) => self.err(format!("kubeconfig changed but cannot be read: {e}")),
        }
    }

    /// `k9rs.kubeconfigs` names other files now: read and watch those.
    pub(super) fn load_kubeconfig_list(&mut self) {
        let from_cli = self
            .cfg
            .source
            .as_ref()
            .is_some_and(|s| s.cli.kubeconfigs.is_some());
        let new = crate::startup::load_kubeconfigs(&self.cfg.kubeconfig_files, from_cli);
        match new {
            Ok(new) if !new.is_empty() => {
                self.adopt_kubeconfigs(new);
                if let Some(tx) = self.watch_tx.clone() {
                    self.watch_kubeconfigs(tx.clone());
                    self.watch_config(tx);
                }
            }
            Ok(_) => self.err("k9rs.kubeconfigs: no contexts in these files"),
            Err(e) => self.err(format!("k9rs.kubeconfigs: {e}")),
        }
    }

    /// Put `new` in the place of the loaded kubeconfigs and act on what differs.
    fn adopt_kubeconfigs(&mut self, new: Kubeconfigs) {
        let old = self.cfg.kubeconfigs.clone();
        self.forget_peers();
        // A file caught between truncation and writing reads as empty.
        if new.is_empty() {
            return;
        }
        let current = self.live.as_ref().map(|l| l.context.clone());
        let same_contexts = old.contexts() == new.contexts();
        let before = current.as_ref().and_then(|c| old.fingerprint(c));
        let after = current.as_ref().and_then(|c| new.fingerprint(c));
        // Kept even when nothing differs: it may come from other files.
        self.cfg.kubeconfigs = Arc::new(new);
        let was = crate::startup::kubeconfig_problems(&old);
        let now = crate::startup::kubeconfig_problems(&self.cfg.kubeconfigs);
        if was != now {
            self.cfg.problems.retain(|p| !was.contains(p));
            self.cfg.problems.extend(now);
            self.problems = [self.cfg.problems.clone(), self.cfg.user_problems.clone()].concat();
            self.flash_problems();
        }
        if same_contexts && before == after && current.is_some() {
            return;
        }
        if !same_contexts {
            if self
                .views
                .last()
                .is_some_and(|v| v.special == Special::Contexts)
            {
                self.replace_top();
                self.push_contexts();
            }
            self.act(Action::Status(
                "kubeconfig changed: contexts updated".into(),
            ));
        }
        if self.connecting.is_some() {
            self.reconnect_if_changed(&old);
            return;
        }
        let Some(context) = current else {
            // Not connected: the new file may be what was missing.
            if !same_contexts || self.views.is_empty() {
                self.start();
            }
            return;
        };
        match (before, after) {
            (_, None) => self.err(format!(
                "context {context:?} is gone from the kubeconfig; staying connected"
            )),
            (Some(b), Some(a)) if b.cluster != a.cluster => {
                // Another cluster behind the same name: nothing on screen holds.
                self.switch_context(&context, None);
                if let Some(arrival) = &mut self.connecting {
                    arrival.note = Some(format!("{context} now points elsewhere: reconnected"));
                }
            }
            (b, a) if b != a => self.reload_credentials(false),
            _ => {}
        }
    }

    /// Put new credentials under the running session; views stay as they are.
    /// A task does it, as a credential plugin takes what time it takes (and the
    /// terminal, if it asks for input). `reauth`: a request failed for lack of
    /// credentials.
    fn reload_credentials(&mut self, reauth: bool) {
        if self.session_busy(Slot::Credentials) {
            // The one running may have read the files of before.
            self.reload_again |= !reauth;
            return;
        }
        let context = self.live.as_ref().map(|l| l.context.clone());
        let opts = match self.connect_options(context.as_deref()) {
            Ok(o) => o,
            Err(e) => return self.err(e),
        };
        let Some(live) = &self.live else { return };
        let session = live.session.clone();
        let kubeconfigs = Arc::clone(&self.cfg.kubeconfigs);
        let get = async move { session.reload_credentials(&kubeconfigs, &opts).await };
        self.fetch_session(Slot::Credentials, get, move |c, done| {
            Box::pin(async move {
                match done {
                    Ok(()) => {
                        if let Some(live) = &c.live {
                            live.access.invalidate_all();
                        }
                        c.act(Action::Status("credentials reloaded".into()));
                    }
                    Err(e) => c.err(format!("cannot use the new credentials: {e}")),
                }
                if reauth {
                    c.last_reauth = Some(Instant::now());
                }
                if std::mem::take(&mut c.reload_again) {
                    c.reload_credentials(false);
                }
            })
        });
    }

    /// A request could not get credentials: run the plugin again, with the
    /// terminal if it wants one.
    pub(super) fn reauthenticate(&mut self) {
        if self.last_reauth.is_some_and(|t| t.elapsed() < REAUTH_PAUSE) {
            return;
        }
        self.reload_credentials(true);
    }

    /// Say which API groups are missing from discovery.
    pub(super) fn report_partial_discovery(&mut self) {
        let failed: Vec<String> = self
            .live
            .as_ref()
            .map(|l| l.discovery.failed_groups().to_vec())
            .unwrap_or_default();
        if !failed.is_empty() {
            self.err(format!(
                "discovery incomplete, kinds of {} are unavailable",
                failed.join(", ")
            ));
        }
    }

    /// The startup message about broken configuration.
    pub(super) fn flash_problems(&self) {
        if let Some(text) = crate::config_errors::flash(&self.problems) {
            self.err(text);
        }
    }
}
