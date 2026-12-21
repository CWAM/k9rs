//! Native port-forwarding (ADR-0004): a local TCP listener per forward, each accepted
//! connection tunnelled to a pod through a WebSocket `portforward` stream.
//!
//! [`PortForwardManager`] (one per cluster session) owns the forwards:
//!
//! * targets are a pod, a service or a workload ([`ForwardTarget`]); service and workload
//!   targets are resolved to a *ready* pod and **re-resolved when that pod goes away**
//!   (health check or a failed connection), with exponential back-off ([`ReconnectPolicy`]);
//! * `localhost` binds both `127.0.0.1` and `::1`; IPv6 literals work (k9s #4398); local
//!   port `0` picks a free port;
//! * a failing connection never takes the listener down;
//! * [`ForwardInfo`] snapshots and a [`ForwardEvent`] broadcast feed the UI;
//! * [`SavedForward`] is the serde form for persisting forwards in `state.yaml`.
//!
//! The cluster side is behind the [`Connector`] trait ([`KubeConnector`] is the real one) so the
//! state machine is tested with a fake.
//!
//! Service ports: for a [`ForwardTarget::Service`] the `container_port` of the spec is the
//! *service* port; it is mapped through the service's `targetPort` (numeric or named) to the
//! pod's port, like `kubectl port-forward svc/x`.

#![allow(clippy::doc_markdown)]

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use k8s_openapi::api::core::v1::{Pod, Service};
use k9rs_core::Gvr;
use kube::Client;
use kube::api::{Api, DynamicObject, ListParams, Portforwarder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio::task::{JoinHandle, JoinSet};

/// A boxed, sendable future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors from port-forward operations.
#[derive(Debug, thiserror::Error)]
pub enum ForwardError {
    /// The target (pod, service, workload) does not exist.
    #[error("{0} not found")]
    NotFound(String),
    /// The target has no ready pod to forward to.
    #[error("no ready pod behind {0}")]
    NoReadyPod(String),
    /// The target cannot be forwarded to (no selector, unsupported kind).
    #[error("{0}")]
    Unsupported(String),
    /// Could not bind the local listener.
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        /// Requested `address:port`.
        addr: String,
        /// Cause.
        #[source]
        source: std::io::Error,
    },
    /// The pod stream could not be opened (not "pod gone").
    #[error("{0}")]
    Connect(String),
    /// Another API error.
    #[error("{0}")]
    Api(String),
}

impl ForwardError {
    fn from_kube(e: &kube::Error, what: &str) -> Self {
        match e {
            kube::Error::Api(s) if s.code == 404 => Self::NotFound(what.to_owned()),
            _ => Self::Api(e.to_string()),
        }
    }

    /// `true` when the error means the pod is gone (reconnect to another).
    pub fn is_pod_gone(&self) -> bool {
        matches!(self, Self::NotFound(_) | Self::NoReadyPod(_))
    }
}

// ---------------------------------------------------------------------------------------
// Specs and info
// ---------------------------------------------------------------------------------------

/// What to forward to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ForwardTarget {
    /// A specific pod.
    Pod {
        /// Namespace.
        ns: String,
        /// Pod name.
        name: String,
    },
    /// A service; forwards to a ready pod behind its selector.
    Service {
        /// Namespace.
        ns: String,
        /// Service name.
        name: String,
    },
    /// A workload (Deployment, StatefulSet, DaemonSet, ReplicaSet, Job, …) selected by its
    /// `spec.selector`.
    Workload {
        /// The workload's resource.
        gvr: Gvr,
        /// Namespace.
        ns: String,
        /// Object name.
        name: String,
    },
}

impl ForwardTarget {
    /// `ns/name` for display.
    pub fn display_name(&self) -> String {
        match self {
            Self::Pod { ns, name }
            | Self::Service { ns, name }
            | Self::Workload { ns, name, .. } => {
                format!("{ns}/{name}")
            }
        }
    }
}

impl fmt::Display for ForwardTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pod { .. } => write!(f, "pod/{}", self.display_name()),
            Self::Service { .. } => write!(f, "svc/{}", self.display_name()),
            Self::Workload { gvr, .. } => write!(f, "{}/{}", gvr.resource, self.display_name()),
        }
    }
}

/// A requested forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortForwardSpec {
    /// Where to forward to.
    pub target: ForwardTarget,
    /// Remote port (for a service: the service port).
    pub container_port: u16,
    /// Local bind address; default `localhost` (IPv4 and IPv6 loopback). IPv6 literals such
    /// as `::1` or `[::1]` are accepted.
    pub local_address: String,
    /// Local port; `0` picks a free one.
    pub local_port: u16,
}

impl PortForwardSpec {
    /// A spec with the default address (`localhost`) and an automatic local port.
    pub fn new(target: ForwardTarget, container_port: u16) -> Self {
        Self {
            target,
            container_port,
            local_address: "localhost".into(),
            local_port: 0,
        }
    }
}

/// Identifies a forward within a manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ForwardId(pub u64);

impl fmt::Display for ForwardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pf-{}", self.0)
    }
}

/// Lifecycle of a forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardState {
    /// Listening and connected to a pod.
    Active,
    /// The pod was lost; looking for a new one.
    Reconnecting,
    /// Gave up (or the pod of a pod target is gone). Remove with [`PortForwardManager::stop`].
    Failed(String),
}

/// A snapshot of one forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardInfo {
    /// Id.
    pub id: ForwardId,
    /// The request.
    pub spec: PortForwardSpec,
    /// Bound local addresses (two for `localhost` when IPv6 is available).
    pub local_addrs: Vec<SocketAddr>,
    /// Current pod name.
    pub pod: Option<String>,
    /// State.
    pub state: ForwardState,
    /// Connections currently open.
    pub connections: u64,
    /// Connections accepted in total.
    pub total_connections: u64,
    /// Bytes sent to the pod.
    pub bytes_out: u64,
    /// Bytes received from the pod.
    pub bytes_in: u64,
}

impl ForwardInfo {
    /// The bound local port.
    pub fn local_port(&self) -> u16 {
        self.local_addrs.first().map_or(0, SocketAddr::port)
    }
}

/// Notifications for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardEvent {
    /// A forward was started.
    Started(ForwardId),
    /// The state changed.
    StateChanged(ForwardId, ForwardState),
    /// The forward now targets another pod.
    PodChanged(ForwardId, String),
    /// A single connection failed (the forward keeps running).
    ConnectionError(ForwardId, String),
    /// The forward was stopped.
    Stopped(ForwardId),
}

// ---------------------------------------------------------------------------------------
// Reconnect policy
// ---------------------------------------------------------------------------------------

/// Back-off policy for re-resolving a lost pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// Delay before the first retry.
    pub initial: Duration,
    /// Upper bound of the delay (doubles each attempt).
    pub max: Duration,
    /// Give up after this many failed attempts; `None` retries forever.
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(500),
            max: Duration::from_secs(15),
            max_attempts: Some(40),
        }
    }
}

/// What to do after a failed re-resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Wait, then try again.
    Retry(Duration),
    /// Stop trying; the forward fails.
    GiveUp,
}

impl ReconnectPolicy {
    /// Decide after `failed_attempts` consecutive failures (1-based).
    pub fn decide(&self, failed_attempts: u32) -> Decision {
        if self.max_attempts.is_some_and(|m| failed_attempts >= m) {
            return Decision::GiveUp;
        }
        let shift = failed_attempts.saturating_sub(1).min(20);
        let d = self.initial.saturating_mul(1u32 << shift);
        Decision::Retry(d.min(self.max))
    }
}

/// Manager settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortForwardConfig {
    /// Re-resolution back-off.
    pub reconnect: ReconnectPolicy,
    /// How often the current pod is checked for liveness.
    pub health_interval: Duration,
}

impl Default for PortForwardConfig {
    fn default() -> Self {
        Self {
            reconnect: ReconnectPolicy::default(),
            health_interval: Duration::from_secs(5),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------------------

/// A pod chosen for a forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPod {
    /// Namespace.
    pub namespace: String,
    /// Pod name.
    pub name: String,
    /// Port inside the pod (after service `targetPort` mapping).
    pub port: u16,
}

/// A byte stream to a pod port.
pub trait AsyncStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncStream for T {}

/// An opened pod stream.
pub struct Opened {
    /// Bytes to and from the pod port.
    pub stream: Box<dyn AsyncStream>,
    /// Resolves with an error message from the pod side (e.g. connection refused inside the
    /// pod), or `None` when the channel closes cleanly.
    pub error: Option<BoxFuture<'static, Option<String>>>,
    /// Kept alive while the connection runs.
    pub guard: Option<Box<dyn Send>>,
}

/// The cluster side of a forward. Implemented by [`KubeConnector`]; fakes implement it in tests.
pub trait Connector: Send + Sync + 'static {
    /// Pick a ready pod for `target` and map `port` to the pod's port.
    fn resolve<'a>(
        &'a self,
        target: &'a ForwardTarget,
        port: u16,
    ) -> BoxFuture<'a, Result<ResolvedPod, ForwardError>>;
    /// Open a stream to the pod port.
    fn open<'a>(&'a self, pod: &'a ResolvedPod) -> BoxFuture<'a, Result<Opened, ForwardError>>;
    /// Whether the pod still exists, is not terminating and is ready.
    fn is_alive<'a>(&'a self, pod: &'a ResolvedPod) -> BoxFuture<'a, bool>;
}

/// Aborts a [`Portforwarder`]'s background task when dropped.
struct AbortOnDrop(Portforwarder);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The real [`Connector`], backed by a `kube::Client`.
#[derive(Clone)]
pub struct KubeConnector {
    client: Client,
}

impl KubeConnector {
    /// Wrap a client.
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    async fn resolve_inner(
        &self,
        target: &ForwardTarget,
        port: u16,
    ) -> Result<ResolvedPod, ForwardError> {
        let what = target.to_string();
        let (ns, selector, svc) = match target {
            ForwardTarget::Pod { ns, name } => return self.resolve_pod(ns, name, port).await,
            ForwardTarget::Workload { gvr, ns, name } if *gvr == Gvr::pods() => {
                return self.resolve_pod(ns, name, port).await;
            }
            ForwardTarget::Service { ns, name } => {
                let api: Api<Service> = Api::namespaced(self.client.clone(), ns);
                let svc = api
                    .get(name)
                    .await
                    .map_err(|e| ForwardError::from_kube(&e, &what))?;
                let sel = svc
                    .spec
                    .as_ref()
                    .and_then(|s| s.selector.as_ref())
                    .map(selector_string);
                match sel {
                    Some(s) if !s.is_empty() => (ns, s, Some(svc)),
                    _ => {
                        return Err(ForwardError::Unsupported(format!(
                            "{what} has no selector (cannot pick a pod)"
                        )));
                    }
                }
            }
            ForwardTarget::Workload { gvr, ns, name } => {
                let ar = crate::util::api_resource(gvr);
                let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), ns, &ar);
                let obj = api
                    .get(name)
                    .await
                    .map_err(|e| ForwardError::from_kube(&e, &what))?;
                let value = serde_json::to_value(&obj).unwrap_or(Value::Null);
                let sel = workload_selector(&value).ok_or_else(|| {
                    ForwardError::Unsupported(format!("{what} has no pod selector"))
                })?;
                (ns, sel, None)
            }
        };
        let pods: Api<Pod> = Api::namespaced(self.client.clone(), ns);
        let list = pods
            .list(&ListParams::default().labels(&selector))
            .await
            .map_err(|e| ForwardError::from_kube(&e, &what))?;
        let pod = pick_pod(list.items).ok_or_else(|| ForwardError::NoReadyPod(what.clone()))?;
        let pod_port = match &svc {
            Some(s) => target_port(s, &pod, port),
            None => port,
        };
        Ok(ResolvedPod {
            namespace: ns.clone(),
            name: pod.metadata.name.unwrap_or_default(),
            port: pod_port,
        })
    }

    async fn resolve_pod(
        &self,
        ns: &str,
        name: &str,
        port: u16,
    ) -> Result<ResolvedPod, ForwardError> {
        let what = format!("pod/{ns}/{name}");
        let api: Api<Pod> = Api::namespaced(self.client.clone(), ns);
        let pod = api
            .get(name)
            .await
            .map_err(|e| ForwardError::from_kube(&e, &what))?;
        if pod.metadata.deletion_timestamp.is_some()
            || pod.status.as_ref().and_then(|s| s.phase.as_deref()) != Some("Running")
        {
            return Err(ForwardError::NoReadyPod(what));
        }
        Ok(ResolvedPod {
            namespace: ns.to_owned(),
            name: name.to_owned(),
            port,
        })
    }
}

impl Connector for KubeConnector {
    fn resolve<'a>(
        &'a self,
        target: &'a ForwardTarget,
        port: u16,
    ) -> BoxFuture<'a, Result<ResolvedPod, ForwardError>> {
        Box::pin(self.resolve_inner(target, port))
    }

    fn open<'a>(&'a self, pod: &'a ResolvedPod) -> BoxFuture<'a, Result<Opened, ForwardError>> {
        Box::pin(async move {
            let api: Api<Pod> = Api::namespaced(self.client.clone(), &pod.namespace);
            let mut pf = api
                .portforward(&pod.name, &[pod.port])
                .await
                .map_err(|e| match &e {
                    kube::Error::Api(s) if s.code == 404 => {
                        ForwardError::NotFound(format!("pod/{}", pod.name))
                    }
                    _ => ForwardError::Connect(e.to_string()),
                })?;
            let stream = pf
                .take_stream(pod.port)
                .ok_or_else(|| ForwardError::Connect("no stream for port".into()))?;
            let error = pf
                .take_error(pod.port)
                .map(|f| Box::pin(f) as BoxFuture<'static, Option<String>>);
            Ok(Opened {
                stream: Box::new(stream),
                error,
                guard: Some(Box::new(AbortOnDrop(pf))),
            })
        })
    }

    fn is_alive<'a>(&'a self, pod: &'a ResolvedPod) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let api: Api<Pod> = Api::namespaced(self.client.clone(), &pod.namespace);
            match api.get(&pod.name).await {
                Ok(p) => pod_is_ready(&p),
                Err(kube::Error::Api(s)) if s.code == 404 => false,
                // Transient API trouble is not evidence that the pod is gone.
                Err(_) => true,
            }
        })
    }
}

// ---------------------------------------------------------------------------------------
// Pure target-resolution helpers
// ---------------------------------------------------------------------------------------

/// `true` for a running, ready pod that is not being deleted.
pub fn pod_is_ready(pod: &Pod) -> bool {
    if pod.metadata.deletion_timestamp.is_some() {
        return false;
    }
    let Some(status) = &pod.status else {
        return false;
    };
    status.phase.as_deref() == Some("Running")
        && status
            .conditions
            .iter()
            .flatten()
            .any(|c| c.type_ == "Ready" && c.status == "True")
}

/// Choose the pod to forward to: ready pods only, oldest first, then by name.
pub fn pick_pod(pods: Vec<Pod>) -> Option<Pod> {
    pods.into_iter().filter(pod_is_ready).min_by(|a, b| {
        let key = |p: &Pod| {
            (
                p.metadata.creation_timestamp.clone(),
                p.metadata.name.clone(),
            )
        };
        key(a).cmp(&key(b))
    })
}

/// `k=v,k2=v2` label selector string (sorted by key).
pub fn selector_string(labels: &BTreeMap<String, String>) -> String {
    labels
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The pod label selector of a workload JSON object (`spec.selector` with `matchLabels` and
/// `matchExpressions`), or `None` if it has none.
pub fn workload_selector(obj: &Value) -> Option<String> {
    let sel = obj.pointer("/spec/selector")?;
    let mut parts = Vec::new();
    if let Some(ml) = sel.get("matchLabels").and_then(Value::as_object) {
        let mut kv: Vec<_> = ml
            .iter()
            .filter_map(|(k, v)| Some((k, v.as_str()?)))
            .collect();
        kv.sort();
        parts.extend(kv.into_iter().map(|(k, v)| format!("{k}={v}")));
    }
    for e in sel
        .get("matchExpressions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let key = e.get("key").and_then(Value::as_str)?;
        let values = e
            .get("values")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        match e.get("operator").and_then(Value::as_str)? {
            "In" => parts.push(format!("{key} in ({values})")),
            "NotIn" => parts.push(format!("{key} notin ({values})")),
            "Exists" => parts.push(key.to_owned()),
            "DoesNotExist" => parts.push(format!("!{key}")),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

/// Map a service port to the pod port through `targetPort` (numeric, or a named container
/// port of `pod`). Unknown ports map to themselves.
pub fn target_port(svc: &Service, pod: &Pod, svc_port: u16) -> u16 {
    use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
    let entry = svc
        .spec
        .as_ref()
        .and_then(|s| s.ports.as_ref())
        .and_then(|ps| ps.iter().find(|p| p.port == i32::from(svc_port)));
    match entry.and_then(|p| p.target_port.as_ref()) {
        Some(IntOrString::Int(n)) => u16::try_from(*n).unwrap_or(svc_port),
        Some(IntOrString::String(name)) => pod
            .spec
            .iter()
            .flat_map(|s| &s.containers)
            .flat_map(|c| c.ports.iter().flatten())
            .find(|p| p.name.as_deref() == Some(name))
            .and_then(|p| u16::try_from(p.container_port).ok())
            .unwrap_or(svc_port),
        None => svc_port,
    }
}

// ---------------------------------------------------------------------------------------
// Local listeners
// ---------------------------------------------------------------------------------------

/// Addresses to bind for `address` without any DNS lookup: `localhost` → both loopbacks,
/// IP literals (`::1`, `[::1]`, `0.0.0.0`) → themselves, other names → `None`.
pub fn literal_listen_addrs(address: &str, port: u16) -> Option<Vec<SocketAddr>> {
    let a = address.trim().trim_start_matches('[').trim_end_matches(']');
    if a.eq_ignore_ascii_case("localhost") || a.is_empty() {
        return Some(vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ]);
    }
    a.parse::<IpAddr>()
        .ok()
        .map(|ip| vec![SocketAddr::new(ip, port)])
}

/// Bind, retrying briefly on `AddrInUse`: a just-stopped forward releases its socket
/// when its aborted task is dropped, which can lag by a scheduler tick.
async fn bind_retry(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let mut tries = 0;
    loop {
        match TcpListener::bind(addr).await {
            Err(e)
                if e.kind() == std::io::ErrorKind::AddrInUse && addr.port() != 0 && tries < 5 =>
            {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            r => return r,
        }
    }
}

/// Bind the listeners for a spec. The first address must bind; the others (IPv6 loopback
/// on hosts without IPv6) are best-effort. With port `0` all share the first port.
pub async fn bind_listeners(address: &str, port: u16) -> std::io::Result<Vec<TcpListener>> {
    let cands = match literal_listen_addrs(address, port) {
        Some(c) => c,
        None => tokio::net::lookup_host((address.trim(), port))
            .await?
            .collect(),
    };
    let mut out: Vec<TcpListener> = Vec::new();
    let mut port = port;
    let mut first_err = None;
    for mut addr in cands {
        addr.set_port(port);
        match bind_retry(addr).await {
            Ok(l) => {
                if out.is_empty() {
                    port = l.local_addr().map_or(port, |a| a.port());
                }
                out.push(l);
            }
            Err(e) if out.is_empty() && first_err.is_none() => first_err = Some(e),
            Err(_) => {}
        }
    }
    if out.is_empty() {
        return Err(first_err.unwrap_or_else(|| std::io::Error::other("no addresses to bind")));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Counters {
    active: AtomicU64,
    total: AtomicU64,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
}

struct Shared {
    state: Mutex<ForwardState>,
    pod: Mutex<Option<String>>,
    counters: Counters,
}

struct Entry {
    spec: PortForwardSpec,
    local_addrs: Vec<SocketAddr>,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

struct Inner {
    connector: Arc<dyn Connector>,
    config: PortForwardConfig,
    forwards: Mutex<BTreeMap<ForwardId, Entry>>,
    next_id: AtomicU64,
    events: broadcast::Sender<ForwardEvent>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for e in self
            .forwards
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            e.task.abort();
        }
    }
}

/// Owns the port-forwards of one cluster session. Cheap to clone (shared state).
#[derive(Clone)]
pub struct PortForwardManager {
    inner: Arc<Inner>,
}

impl fmt::Debug for PortForwardManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortForwardManager").finish_non_exhaustive()
    }
}

impl PortForwardManager {
    /// A manager talking to a real cluster.
    pub fn new(client: Client) -> Self {
        Self::with_connector(
            Arc::new(KubeConnector::new(client)),
            PortForwardConfig::default(),
        )
    }

    /// A manager with a custom connector and settings (tests, alternative transports).
    pub fn with_connector(connector: Arc<dyn Connector>, config: PortForwardConfig) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(Inner {
                connector,
                config,
                forwards: Mutex::new(BTreeMap::new()),
                next_id: AtomicU64::new(1),
                events,
            }),
        }
    }

    /// Subscribe to [`ForwardEvent`]s.
    pub fn subscribe(&self) -> broadcast::Receiver<ForwardEvent> {
        self.inner.events.subscribe()
    }

    /// Resolve the target, bind the local listener and start forwarding.
    ///
    /// Errors (missing target, no ready pod, port in use) are returned here, not later.
    pub async fn start(&self, spec: PortForwardSpec) -> Result<ForwardId, ForwardError> {
        let pod = self
            .inner
            .connector
            .resolve(&spec.target, spec.container_port)
            .await?;
        let listeners = bind_listeners(&spec.local_address, spec.local_port)
            .await
            .map_err(|source| ForwardError::Bind {
                addr: format!("{}:{}", spec.local_address, spec.local_port),
                source,
            })?;
        let local_addrs: Vec<SocketAddr> = listeners
            .iter()
            .filter_map(|l| l.local_addr().ok())
            .collect();
        let id = ForwardId(self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let shared = Arc::new(Shared {
            state: Mutex::new(ForwardState::Active),
            pod: Mutex::new(Some(pod.name.clone())),
            counters: Counters::default(),
        });
        let ctx = Ctx {
            id,
            spec: spec.clone(),
            connector: Arc::clone(&self.inner.connector),
            config: self.inner.config.clone(),
            shared: Arc::clone(&shared),
            events: self.inner.events.clone(),
        };
        let task = tokio::spawn(run_forward(ctx, listeners, pod));
        self.inner
            .forwards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id,
                Entry {
                    spec,
                    local_addrs,
                    shared,
                    task,
                },
            );
        let _ = self.inner.events.send(ForwardEvent::Started(id));
        Ok(id)
    }

    /// Snapshots of all forwards, ordered by id.
    pub fn list(&self) -> Vec<ForwardInfo> {
        let g = self
            .inner
            .forwards
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        g.iter().map(|(id, e)| info_of(*id, e)).collect()
    }

    /// Snapshot of one forward.
    pub fn get(&self, id: ForwardId) -> Option<ForwardInfo> {
        let g = self
            .inner
            .forwards
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        g.get(&id).map(|e| info_of(id, e))
    }

    /// Stop and remove a forward; `false` if the id is unknown.
    pub fn stop(&self, id: ForwardId) -> bool {
        let entry = self
            .inner
            .forwards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        match entry {
            Some(e) => {
                e.task.abort();
                let _ = self.inner.events.send(ForwardEvent::Stopped(id));
                true
            }
            None => false,
        }
    }

    /// Stop every forward.
    pub fn stop_all(&self) {
        let ids: Vec<_> = self.list().into_iter().map(|i| i.id).collect();
        for id in ids {
            self.stop(id);
        }
    }

    /// Start saved forwards, returning each with its outcome. Failures don't stop the rest.
    pub async fn restore(
        &self,
        saved: &[SavedForward],
    ) -> Vec<(SavedForward, Result<ForwardId, ForwardError>)> {
        let mut out = Vec::with_capacity(saved.len());
        for s in saved {
            let res = match s.to_spec() {
                Ok(spec) => self.start(spec).await,
                Err(e) => Err(ForwardError::Unsupported(e)),
            };
            out.push((s.clone(), res));
        }
        out
    }

    /// The current forwards in their persistable form.
    pub fn save(&self) -> Vec<SavedForward> {
        self.list().iter().map(SavedForward::from_info).collect()
    }
}

fn info_of(id: ForwardId, e: &Entry) -> ForwardInfo {
    let c = &e.shared.counters;
    ForwardInfo {
        id,
        spec: e.spec.clone(),
        local_addrs: e.local_addrs.clone(),
        pod: e
            .shared
            .pod
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        state: e
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        connections: c.active.load(Ordering::Relaxed),
        total_connections: c.total.load(Ordering::Relaxed),
        bytes_out: c.bytes_out.load(Ordering::Relaxed),
        bytes_in: c.bytes_in.load(Ordering::Relaxed),
    }
}

// ---------------------------------------------------------------------------------------
// The per-forward task
// ---------------------------------------------------------------------------------------

struct Ctx {
    id: ForwardId,
    spec: PortForwardSpec,
    connector: Arc<dyn Connector>,
    config: PortForwardConfig,
    shared: Arc<Shared>,
    events: broadcast::Sender<ForwardEvent>,
}

impl Ctx {
    fn set_state(&self, st: ForwardState) {
        *self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = st.clone();
        let _ = self.events.send(ForwardEvent::StateChanged(self.id, st));
    }

    fn set_pod(&self, name: &str) {
        *self
            .shared
            .pod
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(name.to_owned());
        let _ = self
            .events
            .send(ForwardEvent::PodChanged(self.id, name.to_owned()));
    }
}

async fn run_forward(ctx: Ctx, listeners: Vec<TcpListener>, first: ResolvedPod) {
    let ctx = Arc::new(ctx);
    let mut tasks: JoinSet<()> = JoinSet::new();
    let (conn_tx, mut conn_rx) = mpsc::channel::<TcpStream>(64);
    for l in listeners {
        let tx = conn_tx.clone();
        tasks.spawn(async move {
            loop {
                match l.accept().await {
                    Ok((s, _)) => {
                        if tx.send(s).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        tracing::debug!("port-forward accept: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        });
    }
    drop(conn_tx);
    let (lost_tx, mut lost_rx) = mpsc::unbounded_channel::<u64>();
    let mut generation = 0u64;
    let mut pod = Arc::new(first);
    let mut health = tokio::time::interval(ctx.config.health_interval);
    health.tick().await;
    loop {
        let lost = tokio::select! {
            Some(stream) = conn_rx.recv() => {
                let (ctx, pod, lost_tx) = (Arc::clone(&ctx), Arc::clone(&pod), lost_tx.clone());
                tasks.spawn(handle_connection(ctx, pod, generation, stream, lost_tx));
                false
            }
            Some(g) = lost_rx.recv() => g == generation,
            _ = health.tick() => !ctx.connector.is_alive(&pod).await,
            else => return,
        };
        if !lost {
            continue;
        }
        match recover(&ctx).await {
            Some(new_pod) => {
                generation += 1;
                pod = Arc::new(new_pod);
                // Stale loss reports from connections of the old pod are ignored by generation.
            }
            None => return,
        }
    }
}

/// Re-resolve a lost pod. `None` ends the forward (state already set to `Failed`).
async fn recover(ctx: &Ctx) -> Option<ResolvedPod> {
    if matches!(ctx.spec.target, ForwardTarget::Pod { .. }) {
        ctx.set_state(ForwardState::Failed("pod is gone".into()));
        return None;
    }
    ctx.set_state(ForwardState::Reconnecting);
    let mut failed = 0u32;
    loop {
        match ctx
            .connector
            .resolve(&ctx.spec.target, ctx.spec.container_port)
            .await
        {
            Ok(p) => {
                ctx.set_pod(&p.name);
                ctx.set_state(ForwardState::Active);
                return Some(p);
            }
            Err(e) => {
                failed += 1;
                tracing::debug!("port-forward re-resolve {}: {e}", ctx.spec.target);
                match ctx.config.reconnect.decide(failed) {
                    Decision::Retry(d) => tokio::time::sleep(d).await,
                    Decision::GiveUp => {
                        ctx.set_state(ForwardState::Failed(format!("gave up reconnecting: {e}")));
                        return None;
                    }
                }
            }
        }
    }
}

async fn handle_connection(
    ctx: Arc<Ctx>,
    pod: Arc<ResolvedPod>,
    generation: u64,
    local: TcpStream,
    lost_tx: mpsc::UnboundedSender<u64>,
) {
    let c = &ctx.shared.counters;
    c.total.fetch_add(1, Ordering::Relaxed);
    c.active.fetch_add(1, Ordering::Relaxed);
    let result = async {
        let opened = ctx.connector.open(&pod).await.inspect_err(|e| {
            if e.is_pod_gone() {
                let _ = lost_tx.send(generation);
            }
        })?;
        let Opened {
            stream,
            error,
            guard,
        } = opened;
        let _guard = guard;
        let (lr, lw) = local.into_split();
        let (rr, rw) = tokio::io::split(stream);
        let up = pump(lr, rw, &c.bytes_out);
        let down = pump(rr, lw, &c.bytes_in);
        let remote_err = async {
            match error {
                Some(f) => match f.await {
                    Some(m) => m,
                    None => std::future::pending().await,
                },
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = async { tokio::join!(up, down) } => Ok(()),
            m = remote_err => Err(ForwardError::Connect(m)),
        }
    }
    .await;
    c.active.fetch_sub(1, Ordering::Relaxed);
    if let Err(e) = result {
        tracing::debug!("port-forward {} connection: {e}", ctx.id);
        let _ = ctx
            .events
            .send(ForwardEvent::ConnectionError(ctx.id, e.to_string()));
    }
}

/// Copy `r` to `w`, counting bytes; shuts `w` down at EOF.
async fn pump<R, W>(mut r: R, mut w: W, counter: &AtomicU64)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                counter.fetch_add(n as u64, Ordering::Relaxed);
                if w.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = w.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// Persistence and annotations
// ---------------------------------------------------------------------------------------

/// A forward in persistable form (for `state.yaml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedForward {
    /// `pod`, `service` or `workload`.
    pub kind: String,
    /// For `workload`: the resource as `group/version/resource` (e.g. `apps/v1/deployments`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gvr: Option<String>,
    /// Namespace.
    pub namespace: String,
    /// Object name.
    pub name: String,
    /// Remote port.
    pub container_port: u16,
    /// Local address.
    #[serde(default = "default_address")]
    pub local_address: String,
    /// Local port (the one that was bound, so a restore reuses it).
    #[serde(default)]
    pub local_port: u16,
}

fn default_address() -> String {
    "localhost".into()
}

impl SavedForward {
    /// From a spec as requested.
    pub fn from_spec(spec: &PortForwardSpec) -> Self {
        let (kind, gvr, ns, name) = match &spec.target {
            ForwardTarget::Pod { ns, name } => ("pod", None, ns, name),
            ForwardTarget::Service { ns, name } => ("service", None, ns, name),
            ForwardTarget::Workload { gvr, ns, name } => {
                ("workload", Some(gvr.to_string()), ns, name)
            }
        };
        Self {
            kind: kind.into(),
            gvr,
            namespace: ns.clone(),
            name: name.clone(),
            container_port: spec.container_port,
            local_address: spec.local_address.clone(),
            local_port: spec.local_port,
        }
    }

    /// From a running forward, keeping the actually bound local port.
    pub fn from_info(info: &ForwardInfo) -> Self {
        let mut s = Self::from_spec(&info.spec);
        s.local_port = info.local_port();
        s
    }

    /// Back to a spec.
    pub fn to_spec(&self) -> Result<PortForwardSpec, String> {
        let (ns, name) = (self.namespace.clone(), self.name.clone());
        let target = match self.kind.as_str() {
            "pod" => ForwardTarget::Pod { ns, name },
            "service" => ForwardTarget::Service { ns, name },
            "workload" => {
                let gvr = self
                    .gvr
                    .as_deref()
                    .ok_or("workload forward without gvr")?
                    .parse::<Gvr>()
                    .map_err(|e| format!("bad gvr: {e}"))?;
                ForwardTarget::Workload { gvr, ns, name }
            }
            other => return Err(format!("unknown forward kind {other:?}")),
        };
        Ok(PortForwardSpec {
            target,
            container_port: self.container_port,
            local_address: self.local_address.clone(),
            local_port: self.local_port,
        })
    }
}

/// A container port: number or name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortRef {
    /// Numeric port.
    Num(u16),
    /// Named container port.
    Name(String),
}

/// One entry of a `k9scli.io/port-forwards` annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortAnnotation {
    /// Container name, if given (`container::…`).
    pub container: Option<String>,
    /// Remote port.
    pub container_port: PortRef,
    /// Local port, if given.
    pub local_port: Option<u16>,
}

/// Parse a k9s port annotation value: comma-separated `8080`, `8080:80`, `web::8080:http`.
///
/// `a` means local `a` → remote `a`; `a:b` means local `a` → remote `b`.
pub fn parse_port_annotation(value: &str) -> Result<Vec<PortAnnotation>, String> {
    let port_ref = |s: &str| -> PortRef {
        s.parse::<u16>()
            .map_or_else(|_| PortRef::Name(s.to_owned()), PortRef::Num)
    };
    let mut out = Vec::new();
    for item in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (container, rest) = match item.split_once("::") {
            Some((c, r)) if !c.is_empty() => (Some(c.to_owned()), r),
            Some(_) => return Err(format!("invalid port-forward specification {item:?}")),
            None => (None, item),
        };
        let (local, remote) = match rest.split_once(':') {
            Some((l, r)) => (l, r),
            None => (rest, rest),
        };
        let local_port = if local.is_empty() {
            None
        } else {
            Some(
                local
                    .parse::<u16>()
                    .map_err(|_| format!("invalid local port in {item:?}"))?,
            )
        };
        if remote.is_empty() {
            return Err(format!("missing container port in {item:?}"));
        }
        out.push(PortAnnotation {
            container,
            container_port: port_ref(remote),
            local_port,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client};
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    fn pod_json(name: &str, ready: bool, created: &str) -> Value {
        json!({"apiVersion":"v1","kind":"Pod",
            "metadata":{"name":name,"namespace":"ns","creationTimestamp":created},
            "spec":{"containers":[{"name":"c","ports":[{"name":"http","containerPort":8080}]}]},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":if ready {"True"} else {"False"}}]}})
    }

    #[test]
    fn backoff_doubles_and_gives_up() {
        let p = ReconnectPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(500),
            max_attempts: Some(5),
        };
        let d: Vec<_> = (1..=5).map(|n| p.decide(n)).collect();
        assert_eq!(
            d,
            [
                Decision::Retry(Duration::from_millis(100)),
                Decision::Retry(Duration::from_millis(200)),
                Decision::Retry(Duration::from_millis(400)),
                Decision::Retry(Duration::from_millis(500)),
                Decision::GiveUp
            ]
        );
        let forever = ReconnectPolicy {
            max_attempts: None,
            ..p
        };
        assert_eq!(
            forever.decide(1000),
            Decision::Retry(Duration::from_millis(500))
        );
    }

    #[test]
    fn listen_addrs_cover_ipv6_and_localhost() {
        let l = literal_listen_addrs("localhost", 80).unwrap();
        assert_eq!(l.len(), 2);
        assert!(l[1].is_ipv6());
        assert_eq!(
            literal_listen_addrs("::1", 1).unwrap(),
            ["[::1]:1".parse().unwrap()]
        );
        assert_eq!(
            literal_listen_addrs("[::1]", 1).unwrap(),
            ["[::1]:1".parse().unwrap()]
        );
        assert_eq!(
            literal_listen_addrs("0.0.0.0", 9).unwrap(),
            ["0.0.0.0:9".parse().unwrap()]
        );
        assert!(literal_listen_addrs("my.host", 9).is_none());
    }

    #[tokio::test]
    async fn auto_port_binds_and_shares_port() {
        let ls = bind_listeners("localhost", 0).await.unwrap();
        let port = ls[0].local_addr().unwrap().port();
        assert_ne!(port, 0);
        assert!(ls.iter().all(|l| l.local_addr().unwrap().port() == port));
    }

    #[tokio::test]
    async fn ipv6_loopback_binds_when_available() {
        match bind_listeners("::1", 0).await {
            Ok(ls) => assert!(ls[0].local_addr().unwrap().is_ipv6()),
            Err(e) => eprintln!("no IPv6 here: {e}"),
        }
    }

    #[test]
    fn selectors() {
        let d = json!({"spec":{"selector":{"matchLabels":{"b":"2","a":"1"},
            "matchExpressions":[{"key":"t","operator":"In","values":["x","y"]},
                                {"key":"k","operator":"Exists"},
                                {"key":"z","operator":"DoesNotExist"}]}}});
        assert_eq!(workload_selector(&d).unwrap(), "a=1,b=2,t in (x,y),k,!z");
        assert!(workload_selector(&json!({"spec":{}})).is_none());
        let labels = BTreeMap::from([
            ("b".to_owned(), "2".to_owned()),
            ("a".to_owned(), "1".to_owned()),
        ]);
        assert_eq!(selector_string(&labels), "a=1,b=2");
    }

    #[test]
    fn picks_oldest_ready_pod() {
        let p = |v: Value| serde_json::from_value::<Pod>(v).unwrap();
        let pods = vec![
            p(pod_json("c", true, "2026-01-03T00:00:00Z")),
            p(pod_json("a", false, "2026-01-01T00:00:00Z")),
            p(pod_json("b", true, "2026-01-02T00:00:00Z")),
        ];
        assert_eq!(pick_pod(pods).unwrap().metadata.name.as_deref(), Some("b"));
        assert!(pick_pod(vec![p(pod_json("a", false, "2026-01-01T00:00:00Z"))]).is_none());
    }

    #[test]
    fn service_target_port_mapping() {
        let svc: Service = serde_json::from_value(json!({"spec":{"ports":[
            {"port":80,"targetPort":8080},{"port":81,"targetPort":"http"},{"port":82}]}}))
        .unwrap();
        let pod: Pod = serde_json::from_value(pod_json("p", true, "2026-01-01T00:00:00Z")).unwrap();
        assert_eq!(target_port(&svc, &pod, 80), 8080);
        assert_eq!(target_port(&svc, &pod, 81), 8080);
        assert_eq!(target_port(&svc, &pod, 82), 82);
        assert_eq!(target_port(&svc, &pod, 9999), 9999);
    }

    #[tokio::test]
    async fn kube_connector_resolves_service_against_fake_server() {
        let (client, handle) = mock_client();
        let server = FakeServer::spawn(handle, |req| match req.path.as_str() {
            "/api/v1/namespaces/ns/services/web" => {
                Reply::ok(json!({"apiVersion":"v1","kind":"Service",
                "metadata":{"name":"web"},
                "spec":{"selector":{"app":"web"},"ports":[{"port":80,"targetPort":"http"}]}}))
            }
            "/api/v1/namespaces/ns/services/headless" => {
                Reply::ok(json!({"apiVersion":"v1","kind":"Service",
                "metadata":{"name":"headless"},"spec":{}}))
            }
            "/api/v1/namespaces/ns/pods" => Reply::list(
                vec![
                    pod_json("web-2", true, "2026-01-02T00:00:00Z"),
                    pod_json("web-1", true, "2026-01-01T00:00:00Z"),
                    pod_json("web-0", false, "2026-01-01T00:00:00Z"),
                ],
                "1",
            ),
            _ => Reply::not_found(),
        });
        let c = KubeConnector::new(client);
        let svc = |n: &str| ForwardTarget::Service {
            ns: "ns".into(),
            name: n.into(),
        };
        let r = c.resolve(&svc("web"), 80).await.unwrap();
        assert_eq!((r.name.as_str(), r.port), ("web-1", 8080));
        let pods = server.matching(&http::Method::GET, "/api/v1/namespaces/ns/pods");
        assert_eq!(pods[0].query_param("labelSelector"), Some("app%3Dweb"));
        assert!(matches!(
            c.resolve(&svc("headless"), 80).await,
            Err(ForwardError::Unsupported(_))
        ));
        assert!(matches!(
            c.resolve(&svc("nope"), 80).await,
            Err(ForwardError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn kube_connector_resolves_workload_selector() {
        let (client, handle) = mock_client();
        let _server = FakeServer::spawn(handle, |req| match req.path.as_str() {
            "/apis/apps/v1/namespaces/ns/deployments/api" => Reply::ok(json!({
                "apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api"},
                "spec":{"selector":{"matchLabels":{"app":"api"}}}})),
            "/api/v1/namespaces/ns/pods" => {
                Reply::list(vec![pod_json("api-1", true, "2026-01-01T00:00:00Z")], "1")
            }
            _ => Reply::not_found(),
        });
        let c = KubeConnector::new(client);
        let t = ForwardTarget::Workload {
            gvr: Gvr::deployments(),
            ns: "ns".into(),
            name: "api".into(),
        };
        assert_eq!(c.resolve(&t, 8080).await.unwrap().name, "api-1");
    }

    #[tokio::test]
    async fn kube_connector_pod_target_must_be_running() {
        let (client, handle) = mock_client();
        let _server = FakeServer::spawn(handle, |req| match req.path.as_str() {
            "/api/v1/namespaces/ns/pods/ok" => {
                Reply::ok(pod_json("ok", true, "2026-01-01T00:00:00Z"))
            }
            "/api/v1/namespaces/ns/pods/pending" => {
                Reply::ok(json!({"apiVersion":"v1","kind":"Pod",
                "metadata":{"name":"pending"},"status":{"phase":"Pending"}}))
            }
            _ => Reply::not_found(),
        });
        let c = KubeConnector::new(client);
        let pod = |n: &str| ForwardTarget::Pod {
            ns: "ns".into(),
            name: n.into(),
        };
        assert_eq!(c.resolve(&pod("ok"), 80).await.unwrap().name, "ok");
        assert!(matches!(
            c.resolve(&pod("pending"), 80).await,
            Err(ForwardError::NoReadyPod(_))
        ));
        assert!(matches!(
            c.resolve(&pod("gone"), 80).await,
            Err(ForwardError::NotFound(_))
        ));
    }

    #[test]
    fn saved_forward_roundtrip() {
        let spec = PortForwardSpec {
            target: ForwardTarget::Workload {
                gvr: Gvr::deployments(),
                ns: "a".into(),
                name: "b".into(),
            },
            container_port: 80,
            local_address: "::1".into(),
            local_port: 9000,
        };
        let saved = SavedForward::from_spec(&spec);
        assert_eq!(saved.gvr.as_deref(), Some("apps/v1/deployments"));
        assert_eq!(saved.to_spec().unwrap(), spec);
        let bad = SavedForward {
            kind: "x".into(),
            ..saved
        };
        assert!(bad.to_spec().is_err());
    }

    #[test]
    fn annotations() {
        let a = parse_port_annotation("8080, 9000:80, web::5000:http").unwrap();
        assert_eq!(
            a[0],
            PortAnnotation {
                container: None,
                container_port: PortRef::Num(8080),
                local_port: Some(8080)
            }
        );
        assert_eq!(a[1].local_port, Some(9000));
        assert_eq!(a[1].container_port, PortRef::Num(80));
        assert_eq!(a[2].container.as_deref(), Some("web"));
        assert_eq!(a[2].container_port, PortRef::Name("http".into()));
        assert!(parse_port_annotation("::80").is_err());
        assert!(parse_port_annotation("x:80").is_err());
    }

    // ---- state machine with a fake connector ------------------------------------------

    struct Fake {
        current: Mutex<String>,
        alive: Mutex<Vec<String>>,
        resolvable: AtomicBool,
        resolves: AtomicU64,
    }

    impl Fake {
        fn new(first: &str) -> Arc<Self> {
            Arc::new(Self {
                current: Mutex::new(first.into()),
                alive: Mutex::new(vec![first.into()]),
                resolvable: AtomicBool::new(true),
                resolves: AtomicU64::new(0),
            })
        }
        fn kill(&self, pod: &str) {
            self.alive.lock().unwrap().retain(|p| p != pod);
        }
        fn replace(&self, new: &str) {
            *self.current.lock().unwrap() = new.into();
            self.alive.lock().unwrap().push(new.into());
        }
    }

    impl Connector for Fake {
        fn resolve<'a>(
            &'a self,
            _t: &'a ForwardTarget,
            port: u16,
        ) -> BoxFuture<'a, Result<ResolvedPod, ForwardError>> {
            Box::pin(async move {
                self.resolves.fetch_add(1, Ordering::Relaxed);
                if !self.resolvable.load(Ordering::Relaxed) {
                    return Err(ForwardError::NoReadyPod("fake".into()));
                }
                let name = self.current.lock().unwrap().clone();
                if !self.alive.lock().unwrap().contains(&name) {
                    return Err(ForwardError::NoReadyPod("fake".into()));
                }
                Ok(ResolvedPod {
                    namespace: "ns".into(),
                    name,
                    port,
                })
            })
        }
        fn open<'a>(&'a self, pod: &'a ResolvedPod) -> BoxFuture<'a, Result<Opened, ForwardError>> {
            Box::pin(async move {
                if !self.alive.lock().unwrap().contains(&pod.name) {
                    return Err(ForwardError::NotFound(pod.name.clone()));
                }
                let (a, mut b) = tokio::io::duplex(4096);
                let tag = format!("{}:", pod.name);
                tokio::spawn(async move {
                    // Echo, prefixed once with the pod name.
                    let _ = b.write_all(tag.as_bytes()).await;
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = b.read(&mut buf).await {
                        if n == 0 || b.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
                Ok(Opened {
                    stream: Box::new(a),
                    error: None,
                    guard: None,
                })
            })
        }
        fn is_alive<'a>(&'a self, pod: &'a ResolvedPod) -> BoxFuture<'a, bool> {
            Box::pin(async move { self.alive.lock().unwrap().contains(&pod.name) })
        }
    }

    fn quick() -> PortForwardConfig {
        PortForwardConfig {
            reconnect: ReconnectPolicy {
                initial: Duration::from_millis(10),
                max: Duration::from_millis(20),
                max_attempts: Some(3),
            },
            health_interval: Duration::from_millis(20),
        }
    }

    fn svc_spec() -> PortForwardSpec {
        PortForwardSpec {
            target: ForwardTarget::Service {
                ns: "ns".into(),
                name: "web".into(),
            },
            container_port: 80,
            local_address: "127.0.0.1".into(),
            local_port: 0,
        }
    }

    async fn roundtrip(port: u16, msg: &[u8]) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(msg).await.unwrap();
        let want = msg.len();
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        // `pod:` prefix + echo
        while got.len() < want + 1 || !got.ends_with(msg) {
            let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0, "closed early: {:?}", String::from_utf8_lossy(&got));
            got.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&got).into_owned()
    }

    async fn wait_for(
        mgr: &PortForwardManager,
        id: ForwardId,
        f: impl Fn(&ForwardInfo) -> bool,
    ) -> ForwardInfo {
        for _ in 0..400 {
            if let Some(i) = mgr.get(id)
                && f(&i)
            {
                return i;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached: {:?}", mgr.get(id));
    }

    #[tokio::test]
    async fn forwards_bytes_and_counts() {
        let fake = Fake::new("pod-a");
        let mgr = PortForwardManager::with_connector(fake, quick());
        let id = mgr.start(svc_spec()).await.unwrap();
        let info = mgr.get(id).unwrap();
        assert_eq!(info.state, ForwardState::Active);
        assert_eq!(info.pod.as_deref(), Some("pod-a"));
        let out = roundtrip(info.local_port(), b"hello").await;
        assert_eq!(out, "pod-a:hello");
        let info = wait_for(&mgr, id, |i| i.bytes_in >= 11).await;
        assert_eq!(info.bytes_out, 5);
        assert_eq!(info.total_connections, 1);
        assert!(mgr.stop(id));
        assert!(!mgr.stop(id));
        assert!(mgr.list().is_empty());
    }

    #[tokio::test]
    async fn reconnects_to_new_pod_after_loss() {
        let fake = Fake::new("pod-a");
        let mgr = PortForwardManager::with_connector(fake.clone(), quick());
        let mut events = mgr.subscribe();
        let id = mgr.start(svc_spec()).await.unwrap();
        let port = mgr.get(id).unwrap().local_port();
        assert!(roundtrip(port, b"x").await.starts_with("pod-a:"));
        fake.kill("pod-a");
        fake.replace("pod-b");
        let info = wait_for(&mgr, id, |i| {
            i.pod.as_deref() == Some("pod-b") && i.state == ForwardState::Active
        })
        .await;
        assert_eq!(info.local_port(), port, "listener stays on the same port");
        assert!(roundtrip(port, b"y").await.starts_with("pod-b:"));
        let mut saw_reconnecting = false;
        while let Ok(e) = events.try_recv() {
            saw_reconnecting |=
                matches!(e, ForwardEvent::StateChanged(_, ForwardState::Reconnecting));
        }
        assert!(saw_reconnecting);
    }

    #[tokio::test]
    async fn gives_up_when_nothing_to_resolve() {
        let fake = Fake::new("pod-a");
        let mgr = PortForwardManager::with_connector(fake.clone(), quick());
        let id = mgr.start(svc_spec()).await.unwrap();
        fake.resolvable.store(false, Ordering::Relaxed);
        fake.kill("pod-a");
        let info = wait_for(&mgr, id, |i| matches!(i.state, ForwardState::Failed(_))).await;
        assert!(matches!(info.state, ForwardState::Failed(m) if m.contains("gave up")));
        assert_eq!(fake.resolves.load(Ordering::Relaxed), 1 + 3);
    }

    #[tokio::test]
    async fn pod_target_fails_instead_of_reconnecting() {
        let fake = Fake::new("pod-a");
        let mgr = PortForwardManager::with_connector(fake.clone(), quick());
        let spec = PortForwardSpec {
            target: ForwardTarget::Pod {
                ns: "ns".into(),
                name: "pod-a".into(),
            },
            ..svc_spec()
        };
        let id = mgr.start(spec).await.unwrap();
        fake.kill("pod-a");
        let info = wait_for(&mgr, id, |i| matches!(i.state, ForwardState::Failed(_))).await;
        assert_eq!(info.state, ForwardState::Failed("pod is gone".into()));
    }

    #[tokio::test]
    async fn start_reports_resolve_and_bind_errors() {
        let fake = Fake::new("pod-a");
        fake.resolvable.store(false, Ordering::Relaxed);
        let mgr = PortForwardManager::with_connector(fake.clone(), quick());
        assert!(matches!(
            mgr.start(svc_spec()).await,
            Err(ForwardError::NoReadyPod(_))
        ));
        fake.resolvable.store(true, Ordering::Relaxed);
        let id = mgr.start(svc_spec()).await.unwrap();
        let port = mgr.get(id).unwrap().local_port();
        let busy = PortForwardSpec {
            local_port: port,
            ..svc_spec()
        };
        assert!(matches!(
            mgr.start(busy).await,
            Err(ForwardError::Bind { .. })
        ));
    }

    #[tokio::test]
    async fn stop_all_and_restore() {
        let fake = Fake::new("pod-a");
        let mgr = PortForwardManager::with_connector(fake, quick());
        mgr.start(svc_spec()).await.unwrap();
        mgr.start(svc_spec()).await.unwrap();
        let saved = mgr.save();
        assert_eq!(saved.len(), 2);
        mgr.stop_all();
        assert!(mgr.list().is_empty());
        let res = mgr.restore(&saved).await;
        assert!(res.iter().all(|(_, r)| r.is_ok()));
        assert_eq!(mgr.list().len(), 2);
        // Saved local ports are reused.
        assert_eq!(mgr.list()[0].local_port(), saved[0].local_port);
    }
}
