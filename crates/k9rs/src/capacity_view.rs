//! `:capacity`: the [`CapacityView`] in the app and the task feeding it from
//! node and pod watches plus usage metrics. Changes are folded into a new
//! report at most once per [`DEBOUNCE`]; closing the view releases the watches.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k9rs_core::Action;
use k9rs_kube::{MetricsState, MetricsSubscription, SharedEvent, SharedSubscription};
use k9rs_resources::MetricsSet;
use k9rs_resources::capacity::CapacityReport;
use k9rs_tui::charts::CapacityView;
use k9rs_tui::{Component, KeyHint, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::live::fill_metrics;
use crate::pulses::Mirror;

/// Minimum time between two reports.
pub const DEBOUNCE: Duration = Duration::from_secs(1);
/// Show what there is after this long, even if a watch has not synced (RBAC).
const PATIENCE: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(100);

/// The view as the shell draws it and the task writes it.
#[derive(Debug, Clone)]
pub struct SharedCapacity(Arc<Mutex<CapacityView>>);

impl SharedCapacity {
    /// A view that is still loading.
    pub fn new(theme: Theme) -> Self {
        Self(Arc::new(Mutex::new(
            CapacityView::default().with_theme(theme),
        )))
    }

    /// Lock the view.
    pub fn lock(&self) -> MutexGuard<'_, CapacityView> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Component for SharedCapacity {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.lock().handle_action(action)
    }
    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        Component::draw(&mut *self.lock(), frame, area);
    }
    fn title(&self) -> String {
        self.lock().title()
    }
    fn hints(&self) -> Vec<KeyHint> {
        self.lock().hints()
    }
}

/// What the feeding task needs. Dropping the task drops the subscriptions.
pub struct CapacityArgs {
    /// Nodes watch.
    pub nodes: SharedSubscription,
    /// Pods watch (all namespaces).
    pub pods: SharedSubscription,
    /// Node metrics.
    pub node_metrics: MetricsSubscription,
    /// Pod metrics.
    pub pod_metrics: MetricsSubscription,
    /// The view to feed.
    pub view: SharedCapacity,
    /// Where redraw requests go.
    pub tx: UnboundedSender<Action>,
}

/// Wait for the next poll; a closed channel never yields again.
async fn next_metrics(sub: &mut MetricsSubscription) -> MetricsState {
    if sub.rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
    sub.rx.borrow_and_update().clone()
}

fn apply(mirror: &mut Mirror<Value>, event: SharedEvent, tx: &UnboundedSender<Action>) -> bool {
    if let SharedEvent::Status(state) = &event {
        let _ = tx.send(Action::ConnState(state.clone()));
    }
    mirror.apply(event, Value::clone)
}

/// Feed the view until the task is aborted.
pub async fn run(mut a: CapacityArgs) {
    let mut nodes = Mirror::default();
    let mut pods = Mirror::default();
    let (mut node_usage, mut pod_usage) = (MetricsState::Pending, MetricsState::Pending);
    let started = tokio::time::Instant::now();
    let mut built: Option<tokio::time::Instant> = None;
    let mut dirty = false;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            Some(e) = a.nodes.recv_shared() => dirty |= apply(&mut nodes, e, &a.tx),
            Some(e) = a.pods.recv_shared() => dirty |= apply(&mut pods, e, &a.tx),
            state = next_metrics(&mut a.node_metrics) => {
                node_usage = state;
                dirty = true;
            }
            state = next_metrics(&mut a.pod_metrics) => {
                pod_usage = state;
                dirty = true;
            }
            _ = tick.tick() => {
                let ready = (nodes.synced() && pods.synced()) || started.elapsed() >= PATIENCE;
                if ready
                    && (dirty || built.is_none())
                    && built.is_none_or(|t| t.elapsed() >= DEBOUNCE)
                {
                    a.view.lock().set_report(report(&nodes, &pods, &node_usage, &pod_usage));
                    built = Some(tokio::time::Instant::now());
                    dirty = false;
                    let _ = a.tx.send(Action::Render);
                }
            }
        }
    }
}

fn report(
    nodes: &Mirror<Value>,
    pods: &Mirror<Value>,
    node_usage: &MetricsState,
    pod_usage: &MetricsState,
) -> CapacityReport {
    let mut set = MetricsSet::new();
    let have_nodes = fill_metrics(&mut set, node_usage);
    let have_pods = fill_metrics(&mut set, pod_usage);
    let name = |v: &Value| {
        v.pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut node_list: Vec<Value> = nodes.values().cloned().collect();
    node_list.sort_by_key(name);
    let pod_list: Vec<Value> = pods.values().cloned().collect();
    CapacityReport::build(
        &node_list,
        &pod_list,
        (have_nodes || have_pods).then_some(&set),
    )
}
