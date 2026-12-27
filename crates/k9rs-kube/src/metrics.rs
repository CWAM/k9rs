//! Polling client for `metrics.k8s.io/v1beta1`.
//!
//! `metrics.k8s.io` has no watch, so [`MetricsClient`] polls — only while at least
//! one [`MetricsSubscription`] exists for a target (the poller task is aborted when
//! the last one drops). Quantities are kept as the raw strings from the API; use
//! [`k9rs_core::Quantity::parse`] to interpret them.
//!
//! A missing or unreachable metrics-server (`404`, `503`, `403`) is not an error:
//! the state becomes [`MetricsState::Unavailable`] (or [`MetricsState::Forbidden`]
//! for `403`) and polling continues, so metrics
//! appear when the server comes up.
//!
//! A user who may not list pod metrics cluster-wide may still be allowed to in
//! some namespaces: a poll of all namespaces that is refused asks the
//! [`MetricsClient::set_fallback_namespaces`] one by one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kube::Client;
use serde::Deserialize;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::error::{Error, Result};

const BASE: &str = "/apis/metrics.k8s.io/v1beta1";

/// `cpu`/`memory` usage as raw quantity strings (`"12m"`, `"34Mi"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Usage {
    /// CPU, e.g. `250m` or `100n`.
    #[serde(default)]
    pub cpu: String,
    /// Memory, e.g. `128Mi` or `1024Ki`.
    #[serde(default)]
    pub memory: String,
}

/// Object metadata subset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct MetricsMeta {
    /// Object name.
    #[serde(default)]
    pub name: String,
    /// Namespace (pods only).
    #[serde(default)]
    pub namespace: Option<String>,
}

/// Usage of one container.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ContainerMetrics {
    /// Container name.
    pub name: String,
    /// Its usage.
    #[serde(default)]
    pub usage: Usage,
}

/// `metrics.k8s.io/v1beta1` `PodMetrics`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PodMetrics {
    /// Name and namespace.
    pub metadata: MetricsMeta,
    /// Sample time (RFC 3339), if reported.
    #[serde(default)]
    pub timestamp: Option<String>,
    /// Sample window, e.g. `15s`.
    #[serde(default)]
    pub window: Option<String>,
    /// Per-container usage.
    #[serde(default)]
    pub containers: Vec<ContainerMetrics>,
}

/// `metrics.k8s.io/v1beta1` `NodeMetrics`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct NodeMetrics {
    /// Name.
    pub metadata: MetricsMeta,
    /// Sample time (RFC 3339), if reported.
    #[serde(default)]
    pub timestamp: Option<String>,
    /// Sample window.
    #[serde(default)]
    pub window: Option<String>,
    /// Node usage.
    #[serde(default)]
    pub usage: Usage,
}

#[derive(Deserialize)]
struct ItemList<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
}

/// What to poll.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MetricsTarget {
    /// Pod metrics in one namespace, or all namespaces for `None`.
    Pods(Option<String>),
    /// Node metrics.
    Nodes,
}

/// Latest polled state of one target.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MetricsState {
    /// No answer yet.
    #[default]
    Pending,
    /// metrics-server is absent or not ready.
    Unavailable,
    /// RBAC refuses the list (`403`). Polling goes on, so usage appears once
    /// it is granted.
    Forbidden,
    /// Latest pod metrics.
    Pods(Arc<Vec<PodMetrics>>),
    /// Latest node metrics.
    Nodes(Arc<Vec<NodeMetrics>>),
}

/// Polling settings.
#[derive(Debug, Clone)]
pub struct MetricsConfig {
    /// Poll interval. Default 15 s (metrics-server's default resolution).
    pub interval: Duration,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
        }
    }
}

struct Poller {
    tx: watch::Sender<MetricsState>,
    refs: usize,
    task: JoinHandle<()>,
}

type Namespaces = Arc<Mutex<Vec<String>>>;

type Pollers = Mutex<HashMap<MetricsTarget, Poller>>;

/// Shared metrics poller. Cheap to clone.
#[derive(Clone)]
pub struct MetricsClient {
    client: Client,
    interval: Arc<watch::Sender<Duration>>,
    fallback: Namespaces,
    pollers: Arc<Pollers>,
}

impl MetricsClient {
    /// Create a client. Nothing is polled until [`subscribe`](Self::subscribe).
    #[expect(clippy::needless_pass_by_value, reason = "a config is handed over")]
    pub fn new(client: Client, cfg: MetricsConfig) -> Self {
        Self {
            client,
            interval: Arc::new(watch::Sender::new(cfg.interval)),
            fallback: Namespaces::default(),
            pollers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Poll every `interval` from now on, running polls included.
    pub fn set_interval(&self, interval: Duration) {
        self.interval.send_if_modified(|old| {
            let changed = *old != interval;
            *old = interval;
            changed
        });
    }

    /// The namespaces to ask for pod metrics when a poll of all of them is
    /// refused.
    pub fn set_fallback_namespaces(&self, namespaces: Vec<String>) {
        *self.fallback.lock().unwrap_or_else(PoisonError::into_inner) = namespaces;
    }

    /// One-shot pod metrics. `Ok(None)` when metrics are unavailable.
    pub async fn fetch_pods(&self, namespace: Option<&str>) -> Result<Option<Vec<PodMetrics>>> {
        fetch_pods(&self.client, namespace).await.map(Result::ok)
    }

    /// One-shot node metrics. `Ok(None)` when metrics are unavailable.
    pub async fn fetch_nodes(&self) -> Result<Option<Vec<NodeMetrics>>> {
        fetch_nodes(&self.client).await.map(Result::ok)
    }

    /// Start (or join) polling `target`. Polling stops when every subscription for
    /// the target has been dropped.
    pub fn subscribe(&self, target: MetricsTarget) -> MetricsSubscription {
        let mut map = self.pollers.lock().unwrap_or_else(PoisonError::into_inner);
        let poller = map.entry(target.clone()).or_insert_with(|| {
            let (tx, _rx) = watch::channel(MetricsState::Pending);
            let task = tokio::spawn(poll_loop(
                self.client.clone(),
                target.clone(),
                tx.clone(),
                self.interval.subscribe(),
                self.fallback.clone(),
            ));
            Poller { tx, refs: 0, task }
        });
        poller.refs += 1;
        MetricsSubscription {
            rx: poller.tx.subscribe(),
            target,
            pollers: Arc::downgrade(&self.pollers),
        }
    }

    /// Number of targets currently being polled.
    pub fn active_pollers(&self) -> usize {
        self.pollers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// A subscription to polled metrics. Dropping it releases the poll.
pub struct MetricsSubscription {
    /// Latest state; use `changed().await` to wait for updates.
    pub rx: watch::Receiver<MetricsState>,
    target: MetricsTarget,
    pollers: std::sync::Weak<Pollers>,
}

impl MetricsSubscription {
    /// The most recent state.
    pub fn latest(&self) -> MetricsState {
        self.rx.borrow().clone()
    }
}

impl Drop for MetricsSubscription {
    fn drop(&mut self) {
        let Some(pollers) = self.pollers.upgrade() else {
            return;
        };
        let mut map = pollers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(p) = map.get_mut(&self.target) {
            p.refs = p.refs.saturating_sub(1);
            if p.refs == 0
                && let Some(p) = map.remove(&self.target)
            {
                p.task.abort();
            }
        }
    }
}

/// The state after a poll answered.
fn state_of<T>(
    answer: std::result::Result<Vec<T>, u16>,
    found: fn(Arc<Vec<T>>) -> MetricsState,
) -> MetricsState {
    match answer {
        Ok(items) => found(Arc::new(items)),
        Err(403) => MetricsState::Forbidden,
        Err(_) => MetricsState::Unavailable,
    }
}

async fn poll_loop(
    client: Client,
    target: MetricsTarget,
    tx: watch::Sender<MetricsState>,
    mut every: watch::Receiver<Duration>,
    fallback: Namespaces,
) {
    let timer = |every: Duration| {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick
    };
    let mut tick = timer(*every.borrow_and_update());
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            // A new interval starts with a poll. A dropped client never changes it.
            Ok(()) = every.changed() => {
                tick = timer(*every.borrow_and_update());
                continue;
            }
        }
        let state = match &target {
            MetricsTarget::Pods(ns) => {
                let mut listed = fetch_pods(&client, ns.as_deref()).await;
                if ns.is_none() && matches!(listed, Ok(Err(403))) {
                    let namespaces = fallback
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    listed = fetch_pods_in(&client, &namespaces).await;
                }
                listed.map(|o| state_of(o, MetricsState::Pods))
            }
            MetricsTarget::Nodes => fetch_nodes(&client)
                .await
                .map(|o| state_of(o, MetricsState::Nodes)),
        };
        match state {
            Ok(s) => {
                tx.send_replace(s);
            }
            // Transient failure: keep the previous state.
            Err(e) => tracing::warn!(error = %e, "metrics poll failed"),
        }
    }
}

/// The items, or the status that says there are no metrics to be had.
type Listed<T> = std::result::Result<Vec<T>, u16>;

async fn fetch_pods(client: &Client, namespace: Option<&str>) -> Result<Listed<PodMetrics>> {
    let path = match namespace {
        Some(ns) => format!("{BASE}/namespaces/{ns}/pods"),
        None => format!("{BASE}/pods"),
    };
    fetch_list(client, &path).await
}

/// The pod metrics of those of `namespaces` that allow listing them; refused
/// (`403`) if none does.
async fn fetch_pods_in(client: &Client, namespaces: &[String]) -> Result<Listed<PodMetrics>> {
    let asked = namespaces.iter().map(|n| fetch_pods(client, Some(n)));
    let mut allowed = None;
    for answer in futures::future::join_all(asked).await {
        if let Ok(items) = answer? {
            allowed.get_or_insert_with(Vec::new).extend(items);
        }
    }
    Ok(allowed.ok_or(403))
}

async fn fetch_nodes(client: &Client) -> Result<Listed<NodeMetrics>> {
    fetch_list(client, &format!("{BASE}/nodes")).await
}

async fn fetch_list<T: serde::de::DeserializeOwned>(
    client: &Client,
    path: &str,
) -> Result<Listed<T>> {
    let req = http::Request::get(path)
        .body(Vec::new())
        .map_err(|e| Error::Discovery(e.to_string()))?;
    match client.request::<ItemList<T>>(req).await {
        Ok(list) => Ok(Ok(list.items)),
        Err(kube::Error::Api(s)) if matches!(s.code, 403 | 404 | 503) => Ok(Err(s.code)),
        Err(e) => Err(e.into()),
    }
}
