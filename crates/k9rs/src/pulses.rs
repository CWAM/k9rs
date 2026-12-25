//! `:pulses`: the [`PulseView`] in the app and the task feeding it.
//!
//! The task holds watches on pods, deployments, events and nodes plus a node
//! metrics subscription; they are released when the view is closed. A sample is
//! recorded once the watches have synced and then every metrics interval.
//! `h` `l` / arrows / `Tab` pick a tile (or a phase on the pods tile) and
//! `Enter` opens its list.

use crate::multi::Watch;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use k9rs_core::{Action, KeyCode};
use k9rs_kube::{MetricsState, MetricsSubscription, SharedEvent, fetch};
use k9rs_resources::MetricsSample;
use k9rs_tui::charts::{PulseSample, PulseView};
use k9rs_tui::{Component, KeyHint, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

/// Warning events this recent count towards the events tile.
pub const WARNING_WINDOW: SignedDuration = SignedDuration::from_hours(1);
/// Samples kept per chart.
const HISTORY: usize = 120;
/// How often the task looks whether a sample is due.
const TICK: Duration = Duration::from_millis(250);

/// What the arrows walk over: a tile of [`PulseView`] and, on the pods tile,
/// one of the phases it counts. `Enter` runs the command.
const STOPS: [(usize, Option<usize>, &str); 7] = [
    (0, None, "nodes"),
    (1, None, "nodes"),
    (2, Some(0), "pods --fields status.phase=Running"),
    (2, Some(1), "pods --fields status.phase=Pending"),
    (2, Some(2), "pods --fields status.phase=Failed"),
    (3, None, "deploy"),
    (4, None, "events"),
];

/// A watched set of objects, reduced to what is needed of each. A re-list
/// replaces the set only once it is complete.
#[derive(Debug)]
pub struct Mirror<T> {
    items: HashMap<(String, String), T>,
    listing: HashMap<(String, String), T>,
    synced: bool,
}

impl<T> Default for Mirror<T> {
    fn default() -> Self {
        Self {
            items: HashMap::new(),
            listing: HashMap::new(),
            synced: false,
        }
    }
}

impl<T> Mirror<T> {
    /// Absorb one event, keeping `reduce(object)`. Returns `true` when the
    /// visible set changed.
    pub fn apply(&mut self, event: SharedEvent, reduce: impl Fn(&Value) -> T) -> bool {
        let key = |o: &Value| {
            let at = |p: &str| o.pointer(p).and_then(Value::as_str).unwrap_or_default();
            (
                at("/metadata/namespace").to_owned(),
                at("/metadata/name").to_owned(),
            )
        };
        match event {
            SharedEvent::Init => {
                self.listing.clear();
                false
            }
            SharedEvent::InitApply(o) => {
                let o = o.value();
                self.listing.insert(key(&o), reduce(&o));
                false
            }
            SharedEvent::InitDone => {
                self.items = std::mem::take(&mut self.listing);
                self.synced = true;
                true
            }
            SharedEvent::Apply(o) => {
                let o = o.value();
                self.items.insert(key(&o), reduce(&o));
                true
            }
            SharedEvent::Delete(o) => self.items.remove(&key(&o)).is_some(),
            SharedEvent::Status(_) => false,
        }
    }

    /// Has the first list completed?
    pub fn synced(&self) -> bool {
        self.synced
    }

    /// The objects.
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.items.values()
    }
}

/// The phase of a pod, as the pods tile counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// `Running`.
    Running,
    /// `Pending`.
    Pending,
    /// `Failed`.
    Failed,
    /// Anything else.
    Other,
}

fn phase(pod: &Value) -> Phase {
    match pod.pointer("/status/phase").and_then(Value::as_str) {
        Some("Running") => Phase::Running,
        Some("Pending") => Phase::Pending,
        Some("Failed") => Phase::Failed,
        _ => Phase::Other,
    }
}

/// Are all wanted replicas of a deployment ready?
fn deployment_ready(d: &Value) -> bool {
    let at = |p: &str| d.pointer(p).and_then(Value::as_i64);
    at("/status/readyReplicas").unwrap_or(0) >= at("/spec/replicas").unwrap_or(1)
}

/// The allocatable `(cores, bytes)` of a node.
fn allocatable(node: &Value) -> (f64, f64) {
    let at = |p: &str| node.pointer(p).and_then(Value::as_str).unwrap_or_default();
    let sample = MetricsSample::parse(
        at("/status/allocatable/cpu"),
        at("/status/allocatable/memory"),
    );
    (sample.cpu.as_f64(), sample.memory.as_f64())
}

/// When a `Warning` event last happened; `None` for other events.
fn warning_time(e: &Value) -> Option<Timestamp> {
    let warning = e.pointer("/type").and_then(Value::as_str) == Some("Warning");
    warning.then(|| fetch::event_time(e)).flatten()
}

/// What the watches have seen; pure, so it is easy to test.
#[derive(Debug, Default)]
pub struct PulseData {
    /// Pods.
    pub pods: Mirror<Phase>,
    /// Deployments: all replicas ready?
    pub deployments: Mirror<bool>,
    /// Events: the time of a warning.
    pub events: Mirror<Option<Timestamp>>,
    /// Nodes: allocatable `(cores, bytes)`.
    pub nodes: Mirror<(f64, f64)>,
    /// Cluster `(cores, bytes)` in use.
    pub usage: Option<(f64, f64)>,
}

impl PulseData {
    /// Feed one pod event.
    pub fn pod(&mut self, e: SharedEvent) {
        self.pods.apply(e, phase);
    }

    /// Feed one deployment event.
    pub fn deployment(&mut self, e: SharedEvent) {
        self.deployments.apply(e, deployment_ready);
    }

    /// Feed one `Event` event.
    pub fn event(&mut self, e: SharedEvent) {
        self.events.apply(e, warning_time);
    }

    /// Feed one node event.
    pub fn node(&mut self, e: SharedEvent) {
        self.nodes.apply(e, allocatable);
    }

    /// Feed a metrics poll.
    pub fn metrics(&mut self, state: &MetricsState) {
        let MetricsState::Nodes(nodes) = state else {
            self.usage = None;
            return;
        };
        self.usage = Some(nodes.iter().fold((0.0, 0.0), |(c, m), n| {
            let used = MetricsSample::parse(&n.usage.cpu, &n.usage.memory);
            (c + used.cpu.as_f64(), m + used.memory.as_f64())
        }));
    }

    /// Have all watches delivered their first list?
    pub fn synced(&self) -> bool {
        self.pods.synced() && self.deployments.synced() && self.events.synced()
    }

    /// The counts as of `now`.
    pub fn sample(&self, now: Timestamp) -> PulseSample {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let pods = |p: Phase| count(self.pods.values().filter(|x| **x == p).count());
        let since = now.checked_sub(WARNING_WINDOW).unwrap_or(Timestamp::MIN);
        let (cpu_cores, memory_bytes) = self.usage.unwrap_or_default();
        let (cpu_allocatable, memory_allocatable) = self
            .nodes
            .values()
            .fold((0.0, 0.0), |(c, m), n| (c + n.0, m + n.1));
        PulseSample {
            cpu_allocatable,
            memory_allocatable,
            cpu_cores,
            memory_bytes,
            pods_running: pods(Phase::Running),
            pods_pending: pods(Phase::Pending),
            pods_failed: pods(Phase::Failed),
            deployments_ready: count(self.deployments.values().filter(|r| **r).count()),
            deployments_total: count(self.deployments.values().count()),
            warning_events: count(
                self.events
                    .values()
                    .filter(|t| t.is_some_and(|t| t >= since))
                    .count(),
            ),
        }
    }
}

/// The view as the shell draws it and the task writes it.
#[derive(Debug, Clone)]
pub struct SharedPulses {
    view: Arc<Mutex<PulseView>>,
    theme: Arc<Theme>,
    /// The namespaces the lists open in; `None`: the active ones.
    scope: Option<Arc<str>>,
}

impl SharedPulses {
    /// An empty pulse grid.
    pub fn new(theme: Theme) -> Self {
        let mut view = PulseView::new(HISTORY);
        view.set_focus(Some(0));
        Self {
            view: Arc::new(Mutex::new(view)),
            theme: Arc::new(theme),
            scope: None,
        }
    }

    /// Open lists in these namespaces (`ns` or `ns1,ns2`).
    #[must_use]
    pub fn with_scope(mut self, scope: Option<String>) -> Self {
        self.scope = scope.map(Arc::from);
        self
    }

    /// Lock the view.
    pub fn lock(&self) -> MutexGuard<'_, PulseView> {
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Component for SharedPulses {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        let Action::Key(k) = action else {
            return Vec::new();
        };
        let n = STOPS.len();
        let mut view = self.lock();
        let cur = STOPS
            .iter()
            .position(|(tile, phase, _)| (Some(*tile), *phase) == (view.focus(), view.phase()))
            .unwrap_or(0);
        let mut go = |to: usize| {
            let (tile, phase, _) = STOPS[to % n];
            view.set_focus(Some(tile));
            view.set_phase(phase);
            vec![Action::Render]
        };
        match k.code {
            KeyCode::Right | KeyCode::Down | KeyCode::Tab | KeyCode::Char('l' | 'j') => go(cur + 1),
            KeyCode::Left | KeyCode::Up | KeyCode::Char('h' | 'k') => go(cur + n - 1),
            KeyCode::Enter => {
                let (tile, _, command) = STOPS[cur];
                let command = match &self.scope {
                    // Nodes are cluster-scoped.
                    Some(ns) if tile > 1 => format!("{command} {ns}"),
                    _ => command.to_owned(),
                };
                vec![Action::Command(command)]
            }
            _ => Vec::new(),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.lock().draw(frame, area, &self.theme);
    }

    fn title(&self) -> String {
        "pulses".to_owned()
    }

    fn hints(&self) -> Vec<KeyHint> {
        vec![KeyHint::new("h/l", "tile"), KeyHint::new("enter", "open")]
    }
}

/// What the feeding task needs. Dropping the task drops the subscriptions.
pub struct PulseArgs {
    /// Pods watch.
    pub pods: Watch,
    /// Deployments watch.
    pub deployments: Watch,
    /// Events watch.
    pub events: Watch,
    /// Nodes watch, for what can be allocated.
    pub nodes: Watch,
    /// Node metrics.
    pub metrics: MetricsSubscription,
    /// The tiles RBAC does not let be filled; their watches are empty.
    pub denied: [bool; PulseView::TILES],
    /// Sampling interval.
    pub interval: Duration,
    /// The view to feed.
    pub view: SharedPulses,
    /// Where redraw requests go.
    pub tx: UnboundedSender<Action>,
}

/// Feed the view until a watch closes (or the task is aborted).
pub async fn run(mut a: PulseArgs) {
    let mut data = PulseData::default();
    // What may not be listed never lists: do not wait for it.
    a.view.lock().set_denied(a.denied);
    for (denied, mirror) in [
        (a.denied[2], &mut data.pods.synced),
        (a.denied[3], &mut data.deployments.synced),
        (a.denied[4], &mut data.events.synced),
    ] {
        *mirror |= denied;
    }
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut recorded: Option<tokio::time::Instant> = None;
    // Metrics arriving after the first sample are worth one more.
    let mut had_usage = false;
    let mut metrics_open = true;
    loop {
        tokio::select! {
            Some(e) = a.pods.recv() => data.pod(e),
            Some(e) = a.deployments.recv() => data.deployment(e),
            Some(e) = a.events.recv() => data.event(e),
            Some(e) = a.nodes.recv() => data.node(e),
            changed = a.metrics.rx.changed(), if metrics_open => {
                if changed.is_err() {
                    metrics_open = false;
                    continue;
                }
                let state = a.metrics.rx.borrow_and_update().clone();
                data.metrics(&state);
                let mut view = a.view.lock();
                view.set_metrics_unavailable(matches!(state, MetricsState::Unavailable));
                let mut denied = a.denied;
                let no_usage = matches!(state, MetricsState::Forbidden);
                denied[0] |= no_usage;
                denied[1] |= no_usage;
                view.set_denied(denied);
                drop(view);
                let _ = a.tx.send(Action::Render);
            }
            _ = tick.tick() => {
                let due = match recorded {
                    None => data.synced(),
                    Some(at) => {
                        at.elapsed() >= a.interval || (!had_usage && data.usage.is_some())
                    }
                };
                if due {
                    let now = Timestamp::now();
                    a.view.lock().record(now, data.sample(now));
                    had_usage = data.usage.is_some();
                    recorded = Some(tokio::time::Instant::now());
                    let _ = a.tx.send(Action::Render);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{Key, PackedObject};
    use serde_json::json;

    #[test]
    fn samples_count_phases_readiness_and_recent_warnings() {
        let now: Timestamp = "2026-01-01T12:00:00Z".parse().expect("time");
        let mut d = PulseData::default();
        let obj = |name: &str, extra: Value| {
            let mut o = json!({"metadata": {"name": name, "namespace": "ns"}});
            if let (Some(o), Some(e)) = (o.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            SharedEvent::InitApply(Arc::new(PackedObject::new(&o).expect("named")))
        };
        for (n, p) in [("a", "Running"), ("b", "Pending"), ("c", "Failed")] {
            d.pod(obj(n, json!({"status": {"phase": p}})));
        }
        d.deployment(obj(
            "ok",
            json!({"spec": {"replicas": 2}, "status": {"readyReplicas": 2}}),
        ));
        d.deployment(obj("bad", json!({"spec": {"replicas": 1}})));
        for (n, kind, at) in [
            ("new", "Warning", "2026-01-01T11:30:00Z"),
            ("old", "Warning", "2026-01-01T09:00:00Z"),
            ("fine", "Normal", "2026-01-01T11:59:00Z"),
        ] {
            d.event(obj(n, json!({"type": kind, "lastTimestamp": at})));
        }
        assert!(!d.synced());
        assert_eq!(d.sample(now).pods_running, 0, "not listed completely yet");
        d.pod(SharedEvent::InitDone);
        d.deployment(SharedEvent::InitDone);
        d.event(SharedEvent::InitDone);
        assert!(d.synced());
        let s = d.sample(now);
        assert_eq!((s.pods_running, s.pods_pending, s.pods_failed), (1, 1, 1));
        assert_eq!((s.deployments_ready, s.deployments_total), (1, 2));
        assert_eq!(s.warning_events, 1);
        d.pod(SharedEvent::Delete(
            json!({"metadata": {"name": "a", "namespace": "ns"}}),
        ));
        assert_eq!(d.sample(now).pods_running, 0);
    }

    #[test]
    fn enter_opens_the_list_of_the_focused_tile() {
        let mut p = SharedPulses::new(Theme::default());
        let key = |code| Action::Key(Key::new(code));
        p.handle_action(&key(KeyCode::Right));
        p.handle_action(&key(KeyCode::Right));
        assert_eq!(
            p.handle_action(&key(KeyCode::Enter)),
            [Action::Command("pods --fields status.phase=Running".into())]
        );
        p.handle_action(&key(KeyCode::Right));
        p.handle_action(&key(KeyCode::Right));
        assert_eq!(
            p.handle_action(&key(KeyCode::Enter)),
            [Action::Command("pods --fields status.phase=Failed".into())]
        );
        p.handle_action(&key(KeyCode::Left));
        p.handle_action(&key(KeyCode::Left));
        p.handle_action(&key(KeyCode::Left));
        p.handle_action(&key(KeyCode::Left));
        p.handle_action(&key(KeyCode::Left));
        assert_eq!(
            p.handle_action(&key(KeyCode::Enter)),
            [Action::Command("events".into())]
        );
    }
}
