//! Controller glue for `:pulses`, `:capacity` and the log pipe (a child module
//! so it can reach the controller's state without widening its API).

use k9rs_config::state::StateFile;
use k9rs_core::{Action, Gvr, Scope};
use k9rs_kube::MetricsTarget;
use k9rs_tui::charts::PulseView;
use k9rs_tui::{DialogValue, FieldKind, FieldSpec, InputDialog};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::gaps::{Limits, Reopen};
use super::{AppController, ViewKind, ViewState};
use crate::actions::suspended;
use crate::capacity_view::{self, CapacityArgs, SharedCapacity};
use crate::command::{LogsCmd, NsArg};
use crate::live::TaskGuard;
use crate::logs::SharedLog;
use crate::logs::{self, LogRequest, LogSession, Matching};
use crate::msg::UiCmd;
use crate::multi::{Namespaces, Watch};
use crate::pipe::{self, PipeDialog, PipeRequest};
use crate::pulses::{self, PulseArgs, SharedPulses};

/// Dialog tokens of the pipe prompt start here (below the container picker's).
const PIPE_TOKENS: u64 = 1 << 62;

/// A finished pipe command.
pub(super) struct PipeDone {
    /// The log view it read.
    log: SharedLog,
    command: String,
    /// Output to show (`None`: it had the terminal).
    result: Result<Option<String>, String>,
}

pub(super) struct PipeState {
    /// The open prompt: its token and the view to read.
    asked: Option<(u64, SharedLog)>,
    /// The open `jaq` prompt, likewise.
    jaq: Option<(u64, SharedLog)>,
    history: Vec<String>,
    pub(super) done: (UnboundedSender<PipeDone>, UnboundedReceiver<PipeDone>),
}

impl Default for PipeState {
    fn default() -> Self {
        Self {
            asked: None,
            jaq: None,
            history: Vec::new(),
            done: unbounded_channel(),
        }
    }
}

impl PipeState {
    pub(super) fn owns(&self, token: u64) -> bool {
        [&self.asked, &self.jaq]
            .into_iter()
            .flatten()
            .any(|(t, _)| *t == token)
    }

    pub(super) fn forget(&mut self) {
        self.asked = None;
        self.jaq = None;
    }
}

/// A view fed by `task`; dropping it stops the task and its subscriptions.
fn panel(kind: ViewKind, name: &str, task: Option<TaskGuard>) -> ViewState {
    let gvr = Gvr::new("k9rs.local", "v1", name);
    ViewState {
        task,
        ..super::extras::blank(kind, gvr)
    }
}

impl AppController {
    /// `:pulses [ns]`.
    pub(super) fn open_pulses(&mut self, ns: Option<NsArg>) {
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return;
        }
        let scope = self.scope_for(&Gvr::pods(), ns);
        self.open_pulses_in(scope);
    }

    pub(super) fn open_pulses_in(&mut self, scope: Namespaces) {
        let kinds = [Gvr::pods(), Gvr::deployments(), Gvr::core("v1", "events")];
        // Nodes too, but what may not be listed of them is left out quietly.
        let mut wanted = kinds.to_vec();
        wanted.push(Gvr::nodes());
        self.with_access(&wanted, scope.clone(), move |c, mut found| {
            let nodes_listable = found.pop().is_some_and(|r| r.permitted);
            let found = found.into_iter().map(Some).collect();
            let limits = c.limits_from(&kinds, found, scope, Reopen::Pulses);
            c.push_pulses(limits, nodes_listable);
        });
    }

    fn push_pulses(&mut self, limits: Limits, nodes_listable: bool) {
        let task_actions = self.task_actions();
        let kinds = [Gvr::pods(), Gvr::deployments(), Gvr::core("v1", "events")];
        let scope_label = limits.asked.label();
        let Some(live) = &self.live else { return };
        let mgr = live.session.reflectors();
        let label = Some(scope_label).filter(|l| l != "all");
        let view = SharedPulses::new(self.cfg.theme.clone()).with_scope(label);
        // A kind that may not be listed is not watched at all.
        let watch = |gvr: &Gvr| match limits.listed(gvr) {
            Some(scope) => super::nav::watch(mgr, gvr, scope, false),
            None => Watch::new(Vec::new()),
        };
        let [pods, deployments, events] = &kinds;
        let mut denied = [false; PulseView::TILES];
        for (tile, gvr) in [(2, pods), (3, deployments), (4, events)] {
            denied[tile] = limits.listed(gvr).is_none();
        }
        let args = PulseArgs {
            pods: watch(pods),
            deployments: watch(deployments),
            events: watch(events),
            // Only for the share of what can be allocated: left out quietly.
            nodes: if nodes_listable {
                super::nav::watch(mgr, &Gvr::nodes(), &Scope::Cluster.into(), false)
            } else {
                Watch::new(Vec::new())
            },
            metrics: live.metrics.subscribe(MetricsTarget::Nodes),
            denied,
            interval: self.cfg.metrics_interval,
            view: view.clone(),
            tx: task_actions,
        };
        let task = TaskGuard(tokio::spawn(pulses::run(args)));
        let state = ViewState {
            limits: Some(limits),
            ..panel(ViewKind::Panel, "pulses", Some(task))
        };
        self.push_view(state, UiCmd::PushPulses(view));
    }

    /// `:capacity [ns|all]`: the pods of the current namespaces, or of `ns`.
    pub(super) fn open_capacity(&mut self, ns: Option<NsArg>) {
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return;
        }
        let scope = self.scope_for(&Gvr::pods(), ns);
        self.open_capacity_in(scope);
    }

    pub(super) fn open_capacity_in(&mut self, scope: Namespaces) {
        // Usage is asked for in the chosen namespaces if not cluster-wide.
        self.metrics_fallback(&scope);
        let kinds = [Gvr::pods(), Gvr::nodes()];
        self.limits_then(kinds.to_vec(), scope, Reopen::Capacity, |c, limits| {
            c.push_capacity(limits);
        });
    }

    fn push_capacity(&mut self, limits: Limits) {
        let task_actions = self.task_actions();
        let kinds = [Gvr::pods(), Gvr::nodes()];
        let Some(live) = &self.live else { return };
        let [pods, nodes] = &kinds;
        // Without the right to list pods there is no narrower list to show.
        let shown = limits.listed(pods).unwrap_or(&limits.asked);
        let label = Some(shown.label()).filter(|l| l != "all");
        let mgr = live.session.reflectors();
        let view = SharedCapacity::new(self.cfg.theme.clone(), label.clone());
        let pod_metrics = match shown.covering() {
            Scope::Namespace(n) => Some(n),
            _ => None,
        };
        let watch = |gvr: &Gvr| match limits.listed(gvr) {
            Some(scope) => super::nav::watch(mgr, gvr, scope, false),
            None => Watch::new(Vec::new()),
        };
        let args = CapacityArgs {
            nodes: watch(nodes),
            pods: watch(pods),
            unlisted: (
                limits.listed(nodes).is_none(),
                limits.listed(pods).is_none(),
            ),
            node_metrics: live.metrics.subscribe(MetricsTarget::Nodes),
            scoped: label.is_some(),
            pod_metrics: live.metrics.subscribe(MetricsTarget::Pods(pod_metrics)),
            view: view.clone(),
            tx: task_actions,
        };
        let task = TaskGuard(tokio::spawn(capacity_view::run(args)));
        let state = ViewState {
            limits: Some(limits),
            ..panel(ViewKind::Panel, "capacity", Some(task))
        };
        self.push_view(state, UiCmd::PushCapacity(view));
    }

    /// `:logs`: follow every pod the command selects.
    pub(super) fn open_matching_logs(&mut self, cmd: LogsCmd) {
        let task_actions = self.task_actions();
        let Some(live) = &self.live else {
            self.err("not connected; use :ctx to pick a context");
            return;
        };
        let namespaces = match self.scope_for(&Gvr::pods(), cmd.namespace) {
            Namespaces::One(Scope::Namespace(n)) => vec![n],
            Namespaces::One(_) => Vec::new(),
            Namespaces::Many(n) => n,
        };
        let place = if namespaces.is_empty() {
            "all".to_owned()
        } else {
            namespaces.join(",")
        };
        let mut title = format!("{place} logs");
        if !cmd.selector.is_empty() {
            title = format!("{title} -l {}", cmd.selector);
        }
        if let Some(name) = &cmd.name {
            title = format!("{title} /{name}");
        }
        if cmd.previous {
            title.push_str(" (previous)");
        }
        let request = LogRequest {
            title,
            namespace: place,
            name: "logs".to_owned(),
            targets: Vec::new(),
            selector: Some(cmd.selector),
            previous: cmd.previous,
            with_pod: true,
            show_source: true,
            matching: Some(Matching {
                namespaces,
                name_regex: cmd.name,
            }),
        };
        let (session, shared) = LogSession::start(
            live.session.client(),
            request,
            &self.cfg.logger,
            logs::Window::from_config(&self.cfg.logger),
            &self.cfg.theme,
            &self.cfg.logs,
            task_actions,
        );
        self.set_log_save_dir(&shared);
        let mut view = panel(ViewKind::Log, "logs", None);
        view.log = Some(session);
        self.push_view(view, UiCmd::PushLog(shared));
    }

    fn top_log(&self) -> Option<&SharedLog> {
        self.views.last()?.log.as_ref().map(|s| &s.view)
    }

    /// `|` in a log view, or `:pipe`.
    pub(super) fn ask_pipe(&mut self) {
        let Some(log) = self.top_log().cloned() else {
            self.err("pipe works in a log view");
            return;
        };
        let token = PIPE_TOKENS + self.next_id;
        self.next_id += 1;
        self.pipe.jaq = None;
        self.pipe.asked = Some((token, log));
        if let Some(path) = &self.cfg.state_path {
            match StateFile::load(path) {
                Ok(state) => self.pipe.history = state.pipe_history,
                Err(e) => tracing::warn!("cannot read the pipe history: {}", e.summary()),
            }
        }
        self.ui(UiCmd::Dialog {
            token,
            dialog: Box::new(PipeDialog::new(self.pipe.history.clone())),
        });
    }

    /// `E` in a log view, or `:jaq`.
    pub(super) fn ask_jaq(&mut self) {
        let Some(log) = self.top_log().cloned() else {
            self.err("jaq works in a log view");
            return;
        };
        let current = log.lock().jaq_expr().unwrap_or_default().to_owned();
        let token = PIPE_TOKENS + self.next_id;
        self.next_id += 1;
        self.pipe.asked = None;
        self.pipe.jaq = Some((token, log));
        let field = FieldSpec::new("jaq", "expression", FieldKind::Text).default_value(current);
        let form = InputDialog::new("jaq filter for JSON lines", vec![field]).with_lines(vec![
            "e.g. select(.level == \"error\") | .msg (empty: off)".into(),
        ]);
        self.ui(UiCmd::Dialog {
            token,
            dialog: Box::new(form),
        });
    }

    /// The answer of the pipe prompt: run the command in the background.
    pub(super) fn pipe_answered(&mut self, value: Option<DialogValue>) {
        if let Some((_, log)) = self.pipe.jaq.take() {
            if let Some(expr) = value.as_ref().and_then(|v| v.field("jaq")) {
                let result = log.lock().set_jaq(expr);
                if let Err(e) = result {
                    self.err(format!("jaq: {}", e.trim_start_matches("jaq: ")));
                }
                self.act(Action::Render);
            }
            return;
        }
        let Some((_, log)) = self.pipe.asked.take() else {
            return;
        };
        let Some(request) = PipeRequest::from_value(value.as_ref()) else {
            return;
        };
        pipe::remember(&mut self.pipe.history, &request.command);
        if let Some(path) = &self.cfg.state_path {
            let saved = StateFile::update(path, |state| {
                pipe::remember(&mut state.pipe_history, &request.command);
            });
            if let Err(e) = saved {
                tracing::warn!(error = %e, "cannot save the pipe history");
            }
        }
        let argv = match request.argv() {
            Ok(a) => a,
            Err(e) => return self.err(e),
        };
        let input = log.lock().visible_text(true);
        let done = self.pipe.done.0.clone();
        let PipeRequest {
            command,
            interactive,
            ..
        } = request;
        self.act(Action::Status(format!("running {command}")));
        let (_, rt) = self.svc.flow();
        tokio::spawn(async move {
            let result = if interactive {
                suspended(rt.suspend.as_ref(), move || {
                    pipe::run_interactive(&argv, input)
                })
                .await
                .unwrap_or_else(|| Err("could not suspend the terminal".into()))
                .map(|()| None)
            } else {
                tokio::task::spawn_blocking(move || pipe::run_captured(&argv, input, pipe::TIMEOUT))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
                    .map(Some)
            };
            let _ = done.send(PipeDone {
                log,
                command,
                result,
            });
        });
    }

    /// Show the output, unless the user has left the log view meanwhile.
    pub(super) fn pipe_finished(&mut self, done: PipeDone) {
        let PipeDone {
            log,
            command,
            result,
        } = done;
        let text = match result {
            Ok(Some(text)) => text,
            Ok(None) => return self.act(Action::Render),
            Err(e) => return self.err(e),
        };
        if !self.top_log().is_some_and(|top| top.same(&log)) {
            return self.act(Action::Status(format!("{command}: output discarded")));
        }
        let view = panel(ViewKind::Detail, "pipe", None);
        self.push_view(
            view,
            UiCmd::PushDetail {
                title: format!("pipe {command}"),
                text,
            },
        );
    }
}
