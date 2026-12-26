//! `:capacity`: the [`CapacityView`] in the app and the task feeding it from
//! node and pod watches plus usage metrics. Changes are folded into a new
//! report at most once per [`DEBOUNCE`]; closing the view releases the watches.
//!
//! In a namespace scope only the pods of those namespaces are watched and
//! counted, and usage is shown for the nodes they run on (it is the whole
//! node's: node metrics cover every pod on it).

use k9rs_core::ConnState;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k9rs_core::Action;
use k9rs_kube::{MetricsState, MetricsSubscription, SharedEvent};
use k9rs_resources::MetricsSet;
use k9rs_resources::capacity::CapacityReport;
use k9rs_tui::charts::CapacityView;
use k9rs_tui::{Component, KeyHint, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::live::fill_metrics;
use crate::multi::Watch;
use crate::pulses::Mirror;

/// Minimum time between two reports.
pub const DEBOUNCE: Duration = Duration::from_secs(1);
/// Show what there is after this long, even if a watch has not synced (RBAC).
const PATIENCE: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(100);

/// The view as the shell draws it and the task writes it.
#[derive(Debug, Clone)]
pub struct SharedCapacity {
    view: Arc<Mutex<CapacityView>>,
    /// The states of the node and pod watches.
    conn: Arc<Mutex<[Option<ConnState>; 2]>>,
}

impl SharedCapacity {
    /// A view that is still loading; `scope` names the namespaces it is
    /// limited to.
    pub fn new(theme: Theme, scope: Option<String>) -> Self {
        let view = CapacityView::default().with_theme(theme).with_scope(scope);
        Self {
            view: Arc::new(Mutex::new(view)),
            conn: Arc::default(),
        }
    }

    /// Lock the view.
    pub fn lock(&self) -> MutexGuard<'_, CapacityView> {
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_conn(&self, watch: usize, state: ConnState) {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)[watch] = Some(state);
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
    fn conn_state(&self) -> Option<ConnState> {
        let conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        conn.iter()
            .any(Option::is_some)
            .then(|| crate::live::combined(conn.iter().flatten()))
    }
}

/// What the feeding task needs. Dropping the task drops the subscriptions.
pub struct CapacityArgs {
    /// Nodes watch.
    pub nodes: Watch,
    /// Pods watch of the scope.
    pub pods: Watch,
    /// RBAC forbids listing `(nodes, pods)`: nothing of them will come.
    pub unlisted: (bool, bool),
    /// Node metrics.
    pub node_metrics: MetricsSubscription,
    /// Only some namespaces are counted.
    pub scoped: bool,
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

fn apply(
    mirror: &mut Mirror<Value>,
    event: SharedEvent,
    watch: usize,
    view: &SharedCapacity,
    tx: &UnboundedSender<Action>,
) -> bool {
    if let SharedEvent::Status(state) = &event {
        view.set_conn(watch, state.clone());
        let _ = tx.send(Action::Render);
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
            Some(e) = a.nodes.recv() => dirty |= apply(&mut nodes, e, 0, &a.view, &a.tx),
            Some(e) = a.pods.recv() => dirty |= apply(&mut pods, e, 1, &a.view, &a.tx),
            state = next_metrics(&mut a.node_metrics) => {
                node_usage = state;
                dirty = true;
            }
            state = next_metrics(&mut a.pod_metrics) => {
                pod_usage = state;
                dirty = true;
            }
            _ = tick.tick() => {
                let ready = (nodes.synced() || a.unlisted.0) && (pods.synced() || a.unlisted.1)
                    || started.elapsed() >= PATIENCE;
                if ready
                    && (dirty || built.is_none())
                    && built.is_none_or(|t| t.elapsed() >= DEBOUNCE)
                {
                    let mut built_report = report(&nodes, &pods, &node_usage, &pod_usage);
                    if a.scoped {
                        built_report.usage_of_occupied_nodes_only();
                    }
                    a.view.lock().set_report(built_report);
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
