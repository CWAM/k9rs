//! Controller glue for the events tab, `:warnings`, the read-only switch,
//! limited RBAC and kubeconfig reloading.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use k9rs_core::{Action, ColumnSpec, Gvr, Scope};
use k9rs_kube::{ConnectOptions, TerminalGate};
use k9rs_tui::ConfirmDialog;
use k9rs_tui::chrome::Rbac;
use serde_json::Value;

use super::{AppController, PICKER_TOKENS, Special, ViewKind, ViewState, view_gvr};
use crate::command::ReadOnlyArg;
use crate::live::{Store, TaskGuard};
use crate::msg::{CtlMsg, UiCmd};
use crate::multi::Namespaces;
use crate::signals;
use crate::{degraded, events_tab, kubeconfig_watch};

/// Do not ask for credentials again sooner than this.
const REAUTH_PAUSE: Duration = Duration::from_secs(30);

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
        let task = tokio::spawn(events_tab::run(
            vg.clone(),
            sub,
            store.clone(),
            self.actions.clone(),
        ));
        self.views.push(ViewState {
            kind: ViewKind::Table,
            view_gvr: vg.clone(),
            scope_ns: namespace,
            special: Special::Events,
            gvr: real,
            containers_of: None,
            table_fallback: false,
            store,
            detail: None,
            decoded: false,
            log: None,
            extra: super::Extra::None,
            task: Some(TaskGuard(task)),
            loc: None,
            mixed: Vec::new(),
        });
        self.ui(UiCmd::PrepareSort {
            column: events_tab::SORT_COLUMN.into(),
            newest_first: true,
        });
        self.ui(UiCmd::PushTable {
            gvr: vg,
            title: format!("events({name})"),
        });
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

    /// The mode a freshly connected context starts in: `--readonly`, else the
    /// context's `readOnly`, else the global setting (as k9s).
    pub(super) fn apply_context_read_only(&mut self, context: Option<bool>) {
        self.context_read_only = context;
        let on = self.cfg.cli_read_only || context.unwrap_or(self.cfg.state.read_only);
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
        // A half-answered action dialog must not survive switching writes off.
        if on {
            self.svc.reset();
        }
        self.state.read_only = on;
        self.ui(UiCmd::ReadOnly(on));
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

    /// What can be shown of `gvr` when `listed` was asked for: the same, or the
    /// namespaces RBAC allows, with an explanation.
    pub(super) async fn restrict(&mut self, gvr: &Gvr, listed: Namespaces) -> Namespaces {
        self.limited = false;
        let Some(live) = &self.live else {
            return listed;
        };
        let access = live.access.clone();
        let default = live.session.default_namespace().to_owned();
        let resource = gvr.resource.clone();
        if !self.namespaced(gvr) {
            if !degraded::may_list(&access, gvr, None).await {
                let hint = if resource == "namespaces" {
                    "; switch with :ns <name>"
                } else {
                    ""
                };
                self.err(format!("RBAC: you may not list {resource}{hint}"));
            }
            return listed;
        }
        match listed.covering() {
            Scope::Namespace(n) => {
                if !degraded::may_list(&access, gvr, Some(&n)).await {
                    self.err(format!("RBAC: you may not list {resource} in {n}"));
                }
                listed
            }
            _ if degraded::may_list(&access, gvr, None).await => listed,
            _ => {
                let tried = degraded::candidates(&listed, &default, &self.favorites.keys());
                let allowed = degraded::listable(&access, gvr, &tried).await;
                if let Some(fallback) = degraded::selection(allowed.clone()) {
                    self.limited = true;
                    self.err(degraded::fallback_message(&resource, &allowed));
                    fallback
                } else {
                    self.err(degraded::forbidden_message(&resource, &tried));
                    listed
                }
            }
        }
    }

    // ----------------------------------------------------------- kubeconfig

    /// Tell the controller when the kubeconfig files change.
    pub fn watch_kubeconfigs(&mut self, tx: tokio::sync::mpsc::UnboundedSender<CtlMsg>) {
        let inputs = self.cfg.kubeconfigs.inputs();
        let changed = move || tx.send(CtlMsg::KubeconfigChanged).is_ok();
        match kubeconfig_watch::watch(inputs, kubeconfig_watch::DEBOUNCE, changed) {
            Ok(w) => self.kubeconfig_watcher = Some(w),
            Err(e) => tracing::warn!(error = %e, "kubeconfig changes will not be noticed"),
        }
    }

    /// Connection settings of `context` (`None`: the current one), with the
    /// terminal for credential plugins and the context's `proxy.address`.
    ///
    /// # Errors
    /// The proxy address is not usable: connecting without it could reach the
    /// cluster a way the user ruled out.
    pub(super) fn connect_options(&self, context: Option<&str>) -> Result<ConnectOptions, String> {
        let suspend = self.svc.suspender();
        let gate: TerminalGate = Arc::new(move |job| {
            // Ctrl-C at the prompt is for the plugin: its failure then comes
            // back as the connection error.
            let guard = signals::hold_interrupt();
            let run = suspend.run(Box::new(job));
            Box::pin(async move {
                run.await;
                drop(guard);
            })
        });
        let kubeconfigs = &self.cfg.kubeconfigs;
        let name = context.or_else(|| kubeconfigs.current_context());
        let proxy_url = match (self.cfg.config_dir.as_deref(), name) {
            (Some(dir), Some(name)) => kubeconfigs
                .context(name)
                .map(|c| crate::user_config::proxy_url(dir, &c.cluster, name))
                .transpose()?
                .flatten(),
            _ => None,
        };
        Ok(ConnectOptions {
            terminal: Some(gate),
            proxy_url,
            ..self.cfg.connect.clone()
        })
    }

    /// Read the kubeconfigs again and act on what changed.
    pub(super) async fn reload_kubeconfigs(&mut self) {
        let new = match self.cfg.kubeconfigs.reload() {
            Ok(n) => n,
            Err(e) => {
                self.err(format!("kubeconfig changed but cannot be read: {e}"));
                return;
            }
        };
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
        if same_contexts && before == after && current.is_some() {
            return;
        }
        self.cfg.kubeconfigs = Arc::new(new);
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
        let Some(context) = current else {
            // Not connected: the new file may be what was missing.
            if !same_contexts || self.views.is_empty() {
                self.start().await;
            }
            return;
        };
        match (before, after) {
            (_, None) => self.err(format!(
                "context {context:?} is gone from the kubeconfig; staying connected"
            )),
            (Some(b), Some(a)) if b.cluster != a.cluster => {
                // Another cluster behind the same name: nothing on screen holds.
                self.switch_context(&context, None).await;
                self.act(Action::Status(format!(
                    "{context} now points elsewhere: reconnected"
                )));
            }
            (b, a) if b != a => self.reload_credentials().await,
            _ => {}
        }
    }

    /// Put new credentials under the running session; views stay as they are.
    async fn reload_credentials(&mut self) {
        let context = self.live.as_ref().map(|l| l.context.clone());
        let opts = match self.connect_options(context.as_deref()) {
            Ok(o) => o,
            Err(e) => return self.err(e),
        };
        let Some(live) = &self.live else { return };
        match live
            .session
            .reload_credentials(&self.cfg.kubeconfigs, &opts)
            .await
        {
            Ok(()) => {
                live.access.invalidate_all();
                self.act(Action::Status("credentials reloaded".into()));
            }
            Err(e) => self.err(format!("cannot use the new credentials: {e}")),
        }
    }

    /// A request could not get credentials: run the plugin again, with the
    /// terminal if it wants one.
    pub(super) async fn reauthenticate(&mut self) {
        if self.last_reauth.is_some_and(|t| t.elapsed() < REAUTH_PAUSE) {
            return;
        }
        self.reload_credentials().await;
        self.last_reauth = Some(Instant::now());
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
