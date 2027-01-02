//! An in-memory fake Kubernetes API server.
//!
//! It speaks enough of the API for `k9rs` (and `kubectl get`) to work against it with no
//! cluster and no container runtime: discovery (classic and aggregated), LIST/WATCH with
//! selectors, `Table` and `PartialObjectMetadata` responses, create/patch/delete, `scale`,
//! pod logs, `exec`/`attach` (an echo shell, see [`SHELL_PROMPT`]) and `portforward`
//! (echoes bytes) over WebSocket, `tar` and `test -d` over a pretend filesystem
//! ([`FakeApi::put_file`]), ephemeral containers, `metrics.k8s.io` and access reviews (in JSON, or
//! in protobuf as client-go sends them). Objects come from the YAML fixtures in
//! `fixtures/` and can be mutated at runtime through [`FakeApi::store`].
//!
//! ```no_run
//! # async fn demo() -> std::io::Result<()> {
//! let (addr, api) = k9rs_fakeapi::FakeApi::start(k9rs_fakeapi::Options::default()).await?;
//! println!("serving on {addr}; kubeconfig:\n{}", api.kubeconfig());
//! # Ok(()) }
//! ```
//!
//! Known simplifications: plain HTTP only (kube-rs accepts `http://` servers), no
//! controllers beyond [`Options::controllers`] (a deleted pod of a `ReplicaSet` comes
//! back), strategic-merge patches are applied as JSON merge patches, and `limit`/`continue`
//! paging is not a consistent snapshot (changes between pages are visible).

mod churn;
mod controllers;
mod files;
mod http;
mod openapi;
mod patch;
mod proto;
mod registry;
mod select;
mod store;
mod stream;
mod synth;
mod table;

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::task::JoinHandle;

pub use http::RequestCount;
pub use registry::Res;
pub use store::{ApiError, EvKind, Event, Key, Store};
pub use stream::PROMPT as SHELL_PROMPT;

const FIXTURES: &[(&str, &str)] = &[
    (
        "00-namespaces.yaml",
        include_str!("../fixtures/00-namespaces.yaml"),
    ),
    ("10-nodes.yaml", include_str!("../fixtures/10-nodes.yaml")),
    (
        "20-workloads.yaml",
        include_str!("../fixtures/20-workloads.yaml"),
    ),
    ("30-config.yaml", include_str!("../fixtures/30-config.yaml")),
    ("40-crd.yaml", include_str!("../fixtures/40-crd.yaml")),
    ("50-events.yaml", include_str!("../fixtures/50-events.yaml")),
    ("60-helm.yaml", include_str!("../fixtures/60-helm.yaml")),
];

/// Flux CD and Argo CD custom resources, their CRDs and a few objects of each
/// in `default` (ADR-0012), for [`Options::extra_fixtures`]. Not loaded by
/// default, so that other tests see the same cluster.
pub const GITOPS_FIXTURES: &str = include_str!("../fixtures/gitops.yaml");

/// Name of the context in the generated kubeconfig.
pub const CONTEXT: &str = "k9rs-fake";
/// Name of the second context (same server, different default namespace).
pub const CONTEXT_KUBE_SYSTEM: &str = "k9rs-fake-system";

/// Server options.
#[derive(Debug, Clone)]
pub struct Options {
    /// Address to bind (default `127.0.0.1:0`, i.e. an automatically picked port).
    pub bind: SocketAddr,
    /// Load the built-in fixtures (default `true`).
    pub builtin_fixtures: bool,
    /// Additional multi-document YAML to load after the built-in fixtures.
    pub extra_fixtures: Vec<String>,
    /// Generate this many synthetic pods in namespaces `load-0`..`load-9`.
    pub pods: usize,
    /// If set, create/update/delete pods in `default` every interval.
    pub churn: Option<Duration>,
    /// Recreate deleted pods of a `ReplicaSet`, as its controller would.
    pub controllers: bool,
    /// Verbs to refuse with 403 and to report as not allowed (`*` = all).
    pub deny: Vec<String>,
    /// Delay between lines of a followed pod log.
    pub log_interval: Duration,
    /// The Kubernetes minor version `/version` reports (`1.<minor>`).
    pub minor: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            builtin_fixtures: true,
            extra_fixtures: vec![],
            pods: 0,
            churn: None,
            controllers: false,
            deny: vec![],
            log_interval: Duration::from_millis(500),
            minor: 35,
        }
    }
}

/// A running fake API server. Dropping it stops the server.
#[derive(Debug)]
pub struct FakeApi {
    addr: SocketAddr,
    store: Arc<Store>,
    tasks: Vec<JoinHandle<()>>,
    runtime: Option<tokio::runtime::Runtime>,
    streams: http::StreamLog,
    counts: http::CountLog,
    files: files::SharedFs,
    deny: http::DenyRules,
    discovery_delay: http::Delay,
    review_delay: http::Delay,
}

impl FakeApi {
    /// Start serving inside the current tokio runtime. Returns the bound address.
    pub async fn start(opts: Options) -> io::Result<(SocketAddr, Self)> {
        let store = Arc::new(Store::new());
        load(&store, &opts).map_err(io::Error::other)?;
        let listener = tokio::net::TcpListener::bind(opts.bind).await?;
        let addr = listener.local_addr()?;
        let streams = http::StreamLog::default();
        let counts = http::CountLog::default();
        let files = files::SharedFs::default();
        let deny: http::DenyRules = Arc::new(std::sync::RwLock::new(opts.deny.clone()));
        let discovery_delay = http::Delay::default();
        let review_delay = http::Delay::default();
        let shared = Arc::new(http::Shared {
            discovery_delay: discovery_delay.clone(),
            review_delay: review_delay.clone(),
            files: files.clone(),
            counts: counts.clone(),
            streams: streams.clone(),
            store: store.clone(),
            deny: deny.clone(),
            log_interval: opts.log_interval,
            minor: opts.minor,
        });
        let app = axum::Router::new()
            .fallback(http::handle)
            .with_state(shared);
        let mut tasks = vec![tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        })];
        if opts.controllers {
            tasks.push(tokio::spawn(controllers::run(store.clone())));
        }
        if let Some(every) = opts.churn {
            tasks.push(tokio::spawn(churn::run(store.clone(), every)));
        }
        Ok((
            addr,
            Self {
                addr,
                store,
                tasks,
                runtime: None,
                streams,
                counts,
                files,
                deny,
                discovery_delay,
                review_delay,
            },
        ))
    }

    /// Start on a private background runtime; for synchronous (e.g. PTY) tests.
    pub fn start_blocking(opts: Options) -> io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let (_, mut api) = rt.block_on(Self::start(opts))?;
        api.runtime = Some(rt);
        Ok(api)
    }

    /// The bound address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Request URIs (path and query) of the `exec`, `attach` and `portforward`
    /// streams opened so far, oldest first.
    pub fn stream_requests(&self) -> Vec<String> {
        self.streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// `LIST` and `WATCH` requests served so far, per resource (see [`RequestCount`]).
    pub fn request_counts(&self) -> std::collections::BTreeMap<String, RequestCount> {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Put a file into a container (`ns/pod/container`) for `tar` to serve.
    pub fn put_file(&self, container: &str, path: &str, data: impl Into<Vec<u8>>) {
        files::lock(&self.files).put(container, path, data.into());
    }

    /// Put a symlink to `to` into a container (`ns/pod/container`).
    pub fn put_link(&self, container: &str, path: &str, to: &str) {
        files::lock(&self.files).link(container, path, to);
    }

    /// What a symlink of a container points at.
    pub fn link(&self, container: &str, path: &str) -> Option<String> {
        files::lock(&self.files).link_target(container, path)
    }

    /// A file of a container (`ns/pod/container`).
    pub fn file(&self, container: &str, path: &str) -> Option<Vec<u8>> {
        files::lock(&self.files).get(container, path)
    }

    /// The paths of a container's files.
    pub fn files(&self, container: &str) -> Vec<String> {
        files::lock(&self.files).paths(container)
    }

    /// Make a container (`ns/pod/container`) one without a `tar` binary.
    pub fn remove_tar(&self, container: &str) {
        files::lock(&self.files)
            .without_tar
            .insert(container.to_owned());
    }

    /// Replace the `--deny` rules, as when someone edits a role binding.
    /// Watches already open carry on, as on a real API server.
    pub fn set_deny(&self, rules: &[&str]) {
        let mut deny = self
            .deny
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *deny = rules.iter().map(|r| (*r).to_owned()).collect();
    }

    /// Answer `/version`, `/api` and `/apis` this much later from now on, so
    /// that a test can act while a client is still connecting.
    pub fn set_discovery_delay(&self, delay: Duration) {
        let millis = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.discovery_delay
            .store(millis, std::sync::atomic::Ordering::Relaxed);
    }

    /// Answer access reviews this much later from now on.
    pub fn set_access_review_delay(&self, delay: Duration) {
        let millis = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.review_delay
            .store(millis, std::sync::atomic::Ordering::Relaxed);
    }

    /// The object store, for mutating state while a test runs.
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// A kubeconfig with contexts [`CONTEXT`] (namespace `default`, current) and
    /// [`CONTEXT_KUBE_SYSTEM`], both pointing at this server.
    pub fn kubeconfig(&self) -> String {
        kubeconfig_for(&self.url())
    }

    /// Write [`Self::kubeconfig`] to `path`.
    pub fn write_kubeconfig(&self, path: &Path) -> io::Result<()> {
        write_kubeconfig(path, &self.url())
    }
}

impl Drop for FakeApi {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
    }
}

/// Kubeconfig text for a server at `url`.
pub fn kubeconfig_for(url: &str) -> String {
    format!(
        "apiVersion: v1
kind: Config
current-context: {CONTEXT}
clusters:
- name: k9rs-fake
  cluster:
    server: {url}
users:
- name: fake
  user:
    token: fake-token
contexts:
- name: {CONTEXT}
  context:
    cluster: k9rs-fake
    user: fake
    namespace: default
- name: {CONTEXT_KUBE_SYSTEM}
  context:
    cluster: k9rs-fake
    user: fake
    namespace: kube-system
"
    )
}

/// Write a kubeconfig for `url` to `path`, creating parent directories.
pub fn write_kubeconfig(path: &Path, url: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, kubeconfig_for(url))
}

fn load(store: &Store, opts: &Options) -> Result<(), String> {
    let mut docs: Vec<Value> = vec![];
    let mut sources: Vec<(&str, &str)> = vec![];
    if opts.builtin_fixtures {
        sources.extend(FIXTURES.iter().copied());
    }
    sources.extend(opts.extra_fixtures.iter().map(|s| ("<extra>", s.as_str())));
    for (name, text) in sources {
        for chunk in split_docs(text) {
            let v: Value = serde_saphyr::from_str(chunk).map_err(|e| format!("{name}: {e}"))?;
            if v.is_object() {
                docs.push(v);
            }
        }
    }
    // CRDs first so that custom resources can be resolved.
    let (crds, rest): (Vec<Value>, Vec<Value>) = docs
        .into_iter()
        .partition(|d| d["kind"] == "CustomResourceDefinition");
    for d in crds.into_iter().chain(rest) {
        store.seed(d)?;
    }
    if opts.pods > 0 {
        let nodes: Vec<String> = store
            .list("", "nodes", None)
            .1
            .iter()
            .filter_map(|n| {
                n.pointer("/metadata/name")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .collect();
        for i in 0..10 {
            store.seed(serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": format!("load-{i}")}}))?;
        }
        store.seed_synthetic(opts.pods, nodes);
    }
    Ok(())
}

fn split_docs(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == "---" {
            out.push(&text[start..pos]);
            start = pos + line.len();
        }
        pos += line.len();
    }
    out.push(&text[start..]);
    out.into_iter().filter(|d| !d.trim().is_empty()).collect()
}
