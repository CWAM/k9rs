//! Logs in the app: option mapping, the `LogEvent` → [`LogView`] adapter and the
//! streaming task.
//!
//! * `l` / `p` on a pod open its logs (all containers when there is more than
//!   one and no default container is annotated; the source is shown as a
//!   prefix), on a container row that container, on a workload
//!   (deployment, statefulset, daemonset, replicaset, job, service) every pod
//!   its selector matches, including pods created later.
//! * The time-window keys of the log view (`0`..`6`, k9s `internal/view/log.go`)
//!   restart the stream with a new [`Window`].
//! * Lines are batched: the task collects events and flushes them into the view
//!   every [`FLUSH`], then asks for one redraw.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k9rs_config::k9rs::LogsSection;
use k9rs_config::k9s::settings::Logger;
use k9rs_core::Action;
use k9rs_core::json::str_at;
use k9rs_filter::selector_string;
use k9rs_kube::{
    LogConn, LogEnd, LogEvent, LogOptions, LogSource, LogStream, LogStreamer, LogTarget, PodQuery,
};
use k9rs_tui::input::MouseInput;
use k9rs_tui::{Component, KeyHint, LogLine, LogStatus, LogView, LogViewConfig, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use regex::Regex;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

/// How often buffered log lines are pushed into the view (about one frame).
pub const FLUSH: Duration = Duration::from_millis(50);
/// Bytes of a "head" read (k9s `maxBytes`).
pub const HEAD_BYTES: i64 = 5000;
/// The annotation naming a pod's default container (kubectl uses it too).
pub const DEFAULT_CONTAINER: &str = "kubectl.kubernetes.io/default-container";

/// Which part of the logs to read; the `0`..`6` keys of the log view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    /// `0`: the last `logger.tail` lines, then follow.
    Tail,
    /// `1`: the first bytes of the log, no follow.
    Head,
    /// `2`..`6`: everything of the last N seconds, then follow.
    Last(i64),
}

impl Window {
    /// The window a digit key selects.
    pub fn from_key(c: char) -> Option<Self> {
        Some(match c {
            '0' => Self::Tail,
            '1' => Self::Head,
            '2' => Self::Last(60),
            '3' => Self::Last(5 * 60),
            '4' => Self::Last(15 * 60),
            '5' => Self::Last(30 * 60),
            '6' => Self::Last(60 * 60),
            _ => return None,
        })
    }

    /// Short label for the status line.
    pub fn label(self) -> String {
        match self {
            Self::Tail => "tail".into(),
            Self::Head => "head".into(),
            Self::Last(s) if s >= 3600 => format!("{}h", s / 3600),
            Self::Last(s) => format!("{}m", s / 60),
        }
    }

    /// The window `logger.sinceSeconds` asks for at open time (`<= 0`: tail).
    pub fn from_config(l: &Logger) -> Self {
        if l.since_seconds > 0 {
            Self::Last(l.since_seconds)
        } else {
            Self::Tail
        }
    }
}

/// Stream options for `window` under the user's `logger:` settings.
///
/// Deviation from k9s: with a time window the tail limit is dropped, so "last
/// 5m" shows the whole five minutes rather than at most `tail` lines of it.
pub fn options(logger: &Logger, previous: bool, window: Window) -> LogOptions {
    let tail = (logger.tail >= 0).then_some(logger.tail);
    let mut o = LogOptions {
        buffer: usize::try_from(logger.log_buffer_size)
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(LogOptions::default().buffer),
        // A previous container's log is finite; there is nothing to follow.
        follow: !previous,
        previous,
        ..LogOptions::default()
    };
    match window {
        Window::Tail => o.tail_lines = tail,
        Window::Head => {
            o.follow = false;
            o.tail_lines = None;
            o.limit_bytes = Some(HEAD_BYTES);
        }
        Window::Last(s) => {
            o.tail_lines = None;
            o.since_seconds = Some(s);
        }
    }
    o
}

/// View settings from the `logger:` section.
pub fn view_config(
    logger: &Logger,
    title: &str,
    namespace: &str,
    pod: &str,
    show_source: bool,
) -> LogViewConfig {
    LogViewConfig {
        title: title.to_owned(),
        namespace: namespace.to_owned(),
        pod: pod.to_owned(),
        buffer: usize::try_from(logger.buffer).unwrap_or(0).max(1),
        show_time: logger.show_time,
        wrap: logger.text_wrap,
        follow: !logger.disable_autoscroll,
        show_source,
        column_lock: logger.column_lock,
        ..LogViewConfig::default()
    }
}

// ------------------------------------------------------------------ targets

/// What to stream and how to present it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRequest {
    /// View title, e.g. `default/web-1`.
    pub title: String,
    /// Namespace (saved file names).
    pub namespace: String,
    /// Pod or workload name (saved file names).
    pub name: String,
    /// Streams to merge.
    pub targets: Vec<LogTarget>,
    /// Workloads: the label selector to follow, so new pods join live. Used
    /// instead of `targets` except for previous-instance logs.
    pub selector: Option<String>,
    /// Previous container instance (`p`).
    pub previous: bool,
    /// Several pods: prefix lines with the pod name.
    pub with_pod: bool,
    /// Several sources: show the prefix from the start.
    pub show_source: bool,
    /// `:logs`: more restrictions on the followed pods than `selector`.
    pub matching: Option<Matching>,
}

/// The namespaces and pod names of a `:logs` selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matching {
    /// Namespaces to look in; empty means all of them.
    pub namespaces: Vec<String>,
    /// Regex the pod name must match (checked when the command was parsed).
    pub name_regex: Option<String>,
}

impl LogRequest {
    /// The followed pods, in words.
    fn described(&self) -> String {
        let selector = self.selector.as_deref().unwrap_or_default();
        let regex = self.matching.as_ref().and_then(|m| m.name_regex.as_ref());
        match regex {
            Some(r) if selector.is_empty() => format!("/{r}"),
            Some(r) => format!("{selector} /{r}"),
            None => selector.to_owned(),
        }
    }
}

fn container_count(pod: &Value) -> usize {
    ["initContainers", "containers", "ephemeralContainers"]
        .iter()
        .filter_map(|k| pod.pointer(&format!("/spec/{k}")).and_then(Value::as_array))
        .map(Vec::len)
        .sum()
}

/// The containers to offer in a picker before showing `pod`'s logs: `None` when
/// there is no choice to make (one container, or an annotated default).
pub fn container_choices(pod: &Value) -> Option<Vec<String>> {
    let annotated = pod
        .pointer("/metadata/annotations")
        .is_some_and(|a| a.get(DEFAULT_CONTAINER).is_some());
    if annotated || container_count(pod) < 2 {
        return None;
    }
    let names = ["initContainers", "containers", "ephemeralContainers"]
        .iter()
        .filter_map(|k| pod.pointer(&format!("/spec/{k}")).and_then(Value::as_array))
        .flatten()
        .filter_map(|c| str_at(c, "/name").map(str::to_owned))
        .collect();
    Some(names)
}

/// The log target of one pod (k9s `podLogOptions`): the named container, else the
/// annotated default, else the only container, else all of them.
pub fn pod_request(pod: &Value, container: Option<&str>, previous: bool) -> Option<LogRequest> {
    let ns = str_at(pod, "/metadata/namespace")?.to_owned();
    let name = str_at(pod, "/metadata/name")?.to_owned();
    let default = str_at(
        pod,
        &format!(
            "/metadata/annotations/{}",
            DEFAULT_CONTAINER.replace('/', "~1")
        ),
    );
    let mut target = LogTarget::pod(&ns, &name);
    let mut multi = false;
    let title;
    if let Some(c) = container {
        target.container = Some(c.to_owned());
        title = format!("{ns}/{name}:{c}");
    } else if let Some(c) = default {
        target.container = Some(c.to_owned());
        title = format!("{ns}/{name}:{c}");
    } else if container_count(pod) > 1 {
        target.all_containers = true;
        multi = true;
        title = format!("{ns}/{name}");
    } else {
        title = format!("{ns}/{name}");
    }
    Some(LogRequest {
        title,
        namespace: ns,
        name,
        targets: vec![target],
        selector: None,
        previous,
        with_pod: false,
        show_source: multi,
        matching: None,
    })
}

/// The label selector of a workload (or service) whose logs mean "all its pods".
pub fn workload_selector(gvr: &k9rs_core::Gvr, obj: &Value) -> Option<String> {
    let ok = matches!(
        (gvr.group.as_str(), gvr.resource.as_str()),
        (
            "apps",
            "deployments" | "statefulsets" | "daemonsets" | "replicasets"
        ) | ("batch", "jobs")
            | ("", "services")
    );
    ok.then(|| selector_string(obj.pointer("/spec/selector")?))
        .flatten()
}

/// The request for all pods matching `selector`. `pods` (names found by the
/// caller) is only needed for `previous`, which reads a fixed set.
pub fn workload_request(
    workload: &Value,
    selector: &str,
    pods: &[String],
    previous: bool,
) -> Option<LogRequest> {
    let ns = str_at(workload, "/metadata/namespace")?.to_owned();
    let name = str_at(workload, "/metadata/name")?.to_owned();
    let targets = pods
        .iter()
        .map(|p| {
            let mut t = LogTarget::pod(&ns, p);
            t.all_containers = true;
            t
        })
        .collect();
    Some(LogRequest {
        title: format!("{ns}/{name}"),
        namespace: ns,
        name,
        targets,
        selector: Some(selector.to_owned()),
        previous,
        with_pod: true,
        show_source: true,
        matching: None,
    })
}

// ------------------------------------------------------------------ adapter

/// Turns [`LogEvent`]s into view input; pure, so it is easy to test.
#[derive(Debug, Default)]
pub struct LogAdapter {
    with_pod: bool,
    states: BTreeMap<(String, String), LogConn>,
    lines: Vec<LogLine>,
    errors: Vec<String>,
    notices: Vec<String>,
    status_changed: bool,
    /// Which pods are followed, when their disappearance is to be reported.
    what: String,
    /// No pod matches at the moment.
    no_pods: bool,
}

/// What [`LogAdapter::take`] hands to the view.
#[derive(Debug, Default, PartialEq)]
pub struct Batch {
    /// New lines, oldest first.
    pub lines: Vec<LogLine>,
    /// The overall status, if it changed.
    pub status: Option<LogStatus>,
    /// Problems worth a flash message.
    pub errors: Vec<String>,
    /// News worth a flash message.
    pub notices: Vec<String>,
}

fn label(source: &LogSource, with_pod: bool) -> String {
    match (source.container.is_empty(), with_pod) {
        (true, _) => source.pod.clone(),
        (false, true) => format!("{}/{}", source.pod, source.container),
        (false, false) => source.container.clone(),
    }
}

impl LogAdapter {
    /// An adapter; `with_pod` prefixes lines with the pod name.
    pub fn new(with_pod: bool) -> Self {
        Self {
            with_pod,
            ..Self::default()
        }
    }

    /// Name the followed pods `what` in messages about them.
    #[must_use]
    pub fn following(mut self, what: String) -> Self {
        self.what = what;
        self
    }

    /// Absorb one event.
    pub fn event(&mut self, ev: LogEvent) {
        match ev {
            LogEvent::Line { source, ts, text } => {
                self.lines.push(LogLine {
                    source: label(&source, self.with_pod),
                    ts,
                    text,
                });
            }
            LogEvent::Status { source, state } => {
                self.states.insert((source.pod, source.container), state);
                self.status_changed = true;
            }
            LogEvent::Error(e) => self.errors.push(e),
            LogEvent::Matching(matching) => {
                self.no_pods = !matching;
                self.status_changed = true;
                if matching {
                    self.states
                        .retain(|_, s| !matches!(s, LogConn::Ended { .. }));
                } else if !self.states.is_empty() {
                    self.notices.push(format!(
                        "all pods matching {} are gone (waiting for new ones)",
                        self.what
                    ));
                }
            }
        }
    }

    /// The overall status: live while any source is, ended when all are.
    pub fn status(&self) -> LogStatus {
        if self.no_pods {
            return LogStatus::Waiting {
                reason: format!("no pods match {} (waiting)", self.what),
            };
        }
        let mut attempt = None;
        let mut ended = Vec::new();
        for s in self.states.values() {
            match s {
                LogConn::Live => return LogStatus::Live,
                LogConn::Reconnecting { attempt: a } => {
                    attempt = Some(attempt.map_or(*a, |b: u32| b.max(*a)));
                }
                LogConn::Ended { reason } => ended.push(reason.clone()),
                LogConn::Connecting => {}
            }
        }
        if let Some(attempt) = attempt {
            return LogStatus::Reconnecting { attempt };
        }
        if !ended.is_empty() && ended.len() == self.states.len() {
            let reason = ended
                .iter()
                .find(|r| matches!(r, LogEnd::Failed(_)))
                .unwrap_or(&ended[0]);
            return LogStatus::Ended {
                reason: reason.to_string(),
            };
        }
        LogStatus::Connecting
    }

    /// Hand over everything collected since the last call.
    pub fn take(&mut self) -> Batch {
        Batch {
            lines: std::mem::take(&mut self.lines),
            status: std::mem::take(&mut self.status_changed).then(|| self.status()),
            errors: std::mem::take(&mut self.errors),
            notices: std::mem::take(&mut self.notices),
        }
    }
}

// --------------------------------------------------------------- shared view

/// A [`LogView`] the streaming task writes into while the shell draws it.
#[derive(Clone)]
pub struct SharedLog(Arc<Mutex<LogView>>);

impl fmt::Debug for SharedLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedLog")
    }
}

impl SharedLog {
    /// Wrap a view.
    pub fn new(view: LogView) -> Self {
        Self(Arc::new(Mutex::new(view)))
    }

    /// Lock the view.
    pub fn lock(&self) -> MutexGuard<'_, LogView> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Is this the same view as `other` (not merely an equal one)?
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Apply one batch.
    pub fn apply(&self, batch: Batch) {
        let mut v = self.lock();
        v.push_many(batch.lines);
        if let Some(s) = batch.status {
            v.set_status(s);
        }
    }
}

/// The shell-side handle of a [`SharedLog`].
pub struct SharedLogView(pub SharedLog);

impl Component for SharedLogView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.0.lock().handle_action(action)
    }
    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.0.lock().draw(frame, area);
    }
    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        self.0.lock().handle_mouse(event)
    }
    fn owns_escape(&self) -> bool {
        self.0.lock().owns_escape()
    }
    fn title(&self) -> String {
        self.0.lock().title()
    }
    fn hints(&self) -> Vec<KeyHint> {
        let mut h = self.0.lock().hints();
        h.push(KeyHint::new("0-6", "tail/head/1m/5m/15m/30m/1h"));
        h
    }
}

/// An open log stream: the view, what it shows and the task feeding it.
/// Dropping it stops the stream.
pub struct LogSession {
    /// The view.
    pub view: SharedLog,
    /// What is streamed.
    pub request: LogRequest,
    /// `k9rs.logs.max_line_bytes`, kept for restarts.
    max_line: usize,
    /// The time window being read.
    window: Window,
    /// What was read before `a` widened it to all containers.
    single: Option<LogRequest>,
    task: Option<JoinHandle<()>>,
}

impl LogSession {
    /// Build the view for `request` and start streaming. Needs a Tokio runtime.
    pub fn start(
        client: &kube::Client,
        request: LogRequest,
        logger: &Logger,
        window: Window,
        theme: &Theme,
        logs: &LogsSection,
        actions: UnboundedSender<Action>,
    ) -> (Self, SharedLog) {
        let mut cfg = view_config(
            logger,
            &request.title,
            &request.namespace,
            &request.name,
            request.show_source,
        );
        cfg.json_pretty = logs.json_pretty;
        let mut view = LogView::new(cfg).with_theme(theme.clone());
        view.set_window_label(if request.previous {
            format!("previous, {}", window.label())
        } else {
            window.label()
        });
        let shared = SharedLog::new(view);
        let mut s = Self {
            view: shared.clone(),
            request,
            max_line: logs.max_line_bytes.max(1024),
            window,
            single: None,
            task: None,
        };
        s.stream(client, logger, window, actions);
        (s, shared)
    }

    fn stream(
        &mut self,
        client: &kube::Client,
        logger: &Logger,
        window: Window,
        actions: UnboundedSender<Action>,
    ) {
        let mut opts = options(logger, self.request.previous, window);
        opts.max_line = self.max_line;
        let request = &self.request;
        let stream = match (&request.selector, &request.matching) {
            (Some(selector), Some(m)) => {
                let query = PodQuery {
                    namespaces: m.namespaces.clone(),
                    selector: selector.clone(),
                    name: m.name_regex.as_deref().and_then(|r| Regex::new(r).ok()),
                };
                LogStreamer::spawn_matching(client, query, &opts)
            }
            (Some(selector), None) if !request.previous => {
                LogStreamer::spawn_selector(client, &request.namespace, selector, &opts)
            }
            _ => LogStreamer::spawn(client, request.targets.clone(), &opts),
        };
        let adapter = LogAdapter::new(request.with_pod).following(request.described());
        self.task = Some(tokio::spawn(pump(
            stream,
            self.view.clone(),
            adapter,
            actions,
        )));
    }

    /// Stop the stream, clear the view and read again with `window`.
    pub fn restart(
        &mut self,
        client: &kube::Client,
        logger: &Logger,
        window: Window,
        actions: UnboundedSender<Action>,
    ) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.window = window;
        {
            let mut v = self.view.lock();
            v.clear();
            v.set_status(LogStatus::Connecting);
            v.set_window_label(if self.request.previous {
                format!("previous, {}", window.label())
            } else {
                window.label()
            });
        }
        self.stream(client, logger, window, actions.clone());
        let _ = actions.send(Action::Render);
    }

    /// k9s `a`: read every container of the pod, or go back to the one read
    /// before. `Ok` says which it is now.
    ///
    /// # Errors
    /// Why there is nothing to toggle.
    pub fn toggle_all_containers(
        &mut self,
        client: &kube::Client,
        logger: &Logger,
        actions: UnboundedSender<Action>,
    ) -> Result<bool, &'static str> {
        let all = if let Some(before) = self.single.take() {
            self.request = before;
            false
        } else {
            let wide = all_containers(&self.request)?;
            self.single = Some(std::mem::replace(&mut self.request, wide));
            true
        };
        {
            let mut v = self.view.lock();
            v.set_title(self.request.title.clone());
            v.set_show_source(self.request.show_source);
        }
        self.restart(client, logger, self.window, actions);
        Ok(all)
    }
}

/// `request` widened to every container of its pod.
fn all_containers(request: &LogRequest) -> Result<LogRequest, &'static str> {
    let mut wide = request.clone();
    match &mut wide.targets[..] {
        [target] if request.selector.is_none() && !target.all_containers => {
            target.all_containers = true;
            target.container = None;
        }
        _ => return Err("this already reads all containers"),
    }
    wide.title = format!("{}/{}", wide.namespace, wide.name);
    wide.show_source = true;
    Ok(wide)
}

impl Drop for LogSession {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// Move events from `stream` into `view`, one batch per [`FLUSH`].
async fn pump(
    mut stream: LogStream,
    view: SharedLog,
    mut adapter: LogAdapter,
    actions: UnboundedSender<Action>,
) {
    let mut tick = tokio::time::interval(FLUSH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut open = true;
    while open {
        tokio::select! {
            ev = stream.rx.recv() => match ev {
                Some(ev) => adapter.event(ev),
                None => open = false,
            },
            _ = tick.tick() => flush(&mut adapter, &view, &actions),
        }
    }
    flush(&mut adapter, &view, &actions);
}

fn flush(adapter: &mut LogAdapter, view: &SharedLog, actions: &UnboundedSender<Action>) {
    let batch = adapter.take();
    if batch == Batch::default() {
        return;
    }
    let errors = batch.errors.clone();
    let notices = batch.notices.clone();
    view.apply(batch);
    for n in notices {
        let _ = actions.send(Action::Status(n));
    }
    for e in errors {
        let _ = actions.send(Action::Error(e));
    }
    let _ = actions.send(Action::Render);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn logger() -> Logger {
        Logger::default()
    }

    fn src(pod: &str, c: &str) -> LogSource {
        LogSource {
            pod: pod.into(),
            container: c.into(),
        }
    }

    #[test]
    fn window_keys_follow_k9s() {
        let w: Vec<_> = "0123456".chars().filter_map(Window::from_key).collect();
        assert_eq!(
            w,
            [
                Window::Tail,
                Window::Head,
                Window::Last(60),
                Window::Last(300),
                Window::Last(900),
                Window::Last(1800),
                Window::Last(3600)
            ]
        );
        assert_eq!(Window::from_key('7'), None);
        let labels: Vec<_> = w.iter().map(|w| w.label()).collect();
        assert_eq!(labels, ["tail", "head", "1m", "5m", "15m", "30m", "1h"]);
    }

    #[test]
    fn the_logger_config_shapes_the_stream_and_the_view() {
        let mut l = logger();
        l.tail = 250;
        let o = options(&l, false, Window::Tail);
        assert!(o.follow && !o.previous);
        assert_eq!(o.tail_lines, Some(250));
        assert_eq!(o.since_seconds, None);

        let o = options(&l, true, Window::Tail);
        assert!(o.previous && !o.follow);

        let o = options(&l, false, Window::Last(300));
        assert_eq!((o.tail_lines, o.since_seconds), (None, Some(300)));

        let o = options(&l, false, Window::Head);
        assert!(!o.follow);
        assert_eq!((o.tail_lines, o.limit_bytes), (None, Some(HEAD_BYTES)));

        l.tail = -1;
        assert_eq!(options(&l, false, Window::Tail).tail_lines, None);

        assert_eq!(Window::from_config(&l), Window::Tail);
        l.since_seconds = 900;
        assert_eq!(Window::from_config(&l), Window::Last(900));

        l.log_buffer_size = 7;
        assert_eq!(options(&l, false, Window::Tail).buffer, 7);
        l.log_buffer_size = 0;
        let fallback = LogOptions::default().buffer;
        assert_eq!(options(&l, false, Window::Tail).buffer, fallback);

        let l = Logger {
            buffer: 42,
            show_time: true,
            text_wrap: true,
            disable_autoscroll: true,
            ..Logger::default()
        };
        let c = view_config(&l, "ns/p", "ns", "p", true);
        assert_eq!(c.buffer, 42);
        assert!(c.show_time && c.wrap && !c.follow && c.show_source);
        assert_eq!(c.title, "ns/p");
    }

    #[test]
    fn pod_targets_follow_k9s_container_rules() {
        let pod = |extra: Value| {
            let mut p = json!({"metadata": {"name": "web", "namespace": "ns"},
                "spec": {"containers": [{"name": "app"}]}});
            if let (Some(m), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                for (k, v) in e {
                    m.insert(k.clone(), v.clone());
                }
            }
            p
        };
        // One container: the API picks it, no prefix.
        let r = pod_request(&pod(json!({})), None, false).unwrap();
        assert_eq!(r.targets[0].container, None);
        assert!(!r.targets[0].all_containers && !r.show_source);
        // Several: all of them, with a prefix.
        let two = json!({"spec": {"containers": [{"name": "app"}, {"name": "side"}]}});
        let r = pod_request(&pod(two.clone()), None, true).unwrap();
        assert!(r.targets[0].all_containers && r.show_source && r.previous);
        // An explicit container (from the containers view) wins.
        let r = pod_request(&pod(two.clone()), Some("side"), false).unwrap();
        assert_eq!(r.targets[0].container.as_deref(), Some("side"));
        assert!(!r.targets[0].all_containers);
        assert_eq!(r.title, "ns/web:side");
        // So does the annotated default.
        let mut p = pod(two);
        p["metadata"]["annotations"] = json!({DEFAULT_CONTAINER: "app"});
        let r = pod_request(&p, None, false).unwrap();
        assert_eq!(r.targets[0].container.as_deref(), Some("app"));
    }

    #[test]
    fn one_container_widens_to_all_of_them_and_workloads_do_not() {
        let pod = json!({"metadata": {"namespace": "d", "name": "p"},
            "spec": {"containers": [{"name": "a"}, {"name": "b"}]}});
        let one = pod_request(&pod, Some("b"), false).unwrap();
        let wide = all_containers(&one).unwrap();
        assert_eq!((wide.title.as_str(), wide.show_source), ("d/p", true));
        assert!(wide.targets[0].all_containers && wide.targets[0].container.is_none());
        assert!(all_containers(&wide).is_err());
        let workload = workload_request(&pod, "app=x", &[], false).unwrap();
        assert!(all_containers(&workload).is_err());
    }

    #[test]
    fn workloads_need_a_selector_and_get_every_pod() {
        let d = json!({"metadata": {"name": "web", "namespace": "ns"},
            "spec": {"selector": {"matchLabels": {"app": "web"}}}});
        assert_eq!(
            workload_selector(&k9rs_core::Gvr::deployments(), &d).as_deref(),
            Some("app=web")
        );
        assert_eq!(workload_selector(&k9rs_core::Gvr::pods(), &d), None);
        let r = workload_request(&d, "app=web", &["web-1".into(), "web-2".into()], true).unwrap();
        assert_eq!(r.targets.len(), 2);
        assert_eq!(r.selector.as_deref(), Some("app=web"));
        let service = json!({"spec": {"selector": {"app": "web"}}});
        let services = k9rs_core::Gvr::core("v1", "services");
        assert_eq!(
            workload_selector(&services, &service).as_deref(),
            Some("app=web")
        );
        assert!(r.targets.iter().all(|t| t.all_containers));
        assert!(r.with_pod && r.show_source);
    }

    #[test]
    fn adapter_labels_lines_and_merges_status() {
        let mut a = LogAdapter::new(true);
        a.event(LogEvent::Status {
            source: src("web-1", "app"),
            state: LogConn::Connecting,
        });
        assert_eq!(a.take().status, Some(LogStatus::Connecting));
        a.event(LogEvent::Line {
            source: src("web-1", "app"),
            ts: None,
            text: "hello".into(),
        });
        a.event(LogEvent::Status {
            source: src("web-1", "app"),
            state: LogConn::Live,
        });
        a.event(LogEvent::Error("boom".into()));
        let b = a.take();
        assert_eq!(b.lines[0].source, "web-1/app");
        assert_eq!(b.status, Some(LogStatus::Live));
        assert_eq!(b.errors, ["boom"]);
        assert_eq!(a.take(), Batch::default(), "nothing is delivered twice");

        // One source ends, the other still lives: still live.
        a.event(LogEvent::Status {
            source: src("web-2", "app"),
            state: LogConn::Ended {
                reason: LogEnd::ContainerTerminated,
            },
        });
        assert_eq!(a.take().status, Some(LogStatus::Live));
        a.event(LogEvent::Status {
            source: src("web-1", "app"),
            state: LogConn::Ended {
                reason: LogEnd::Completed,
            },
        });
        assert!(matches!(a.take().status, Some(LogStatus::Ended { .. })));

        // Lines of a single pod carry only the container.
        let mut a = LogAdapter::new(false);
        a.event(LogEvent::Line {
            source: src("web-1", "app"),
            ts: None,
            text: "x".into(),
        });
        assert_eq!(a.take().lines[0].source, "app");
    }
}
