//! [`ClusterSession`]: one connection to one cluster context.

use std::time::Duration;

use futures::StreamExt;
use k9rs_core::{ConnState, Gvr, Scope, WatchEvent};
use kube::Client;
use kube::config::KubeConfigOptions;
use kube::runtime::{WatchStreamExt, watcher};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::error::{Error, Result};
use crate::kubeconfig::Kubeconfigs;
use crate::reflector::{ReflectorConfig, ReflectorManager};
use crate::util::{convert_event, dynamic_api};

/// Version information reported by the API server's `/version` endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerVersion {
    /// e.g. `v1.30.2`.
    pub git_version: String,
    /// Major version string, e.g. `1`.
    pub major: String,
    /// Minor version string, e.g. `30` or `30+`.
    pub minor: String,
    /// e.g. `linux/amd64`.
    pub platform: String,
}

/// Options for [`ClusterSession::connect_with`].
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Deadline for every step of connecting (client construction, credential
    /// plugins, the `/version` request). Default 10 s.
    pub timeout: Duration,
    /// Settings of the session's [`ReflectorManager`].
    pub reflector: ReflectorConfig,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            reflector: ReflectorConfig::default(),
        }
    }
}

/// One connection to one cluster context. Cheap to clone; clones share the
/// client and the [`ReflectorManager`]. Dropping the last clone aborts all watches.
#[derive(Clone)]
pub struct ClusterSession {
    client: Client,
    context: Option<String>,
    default_namespace: String,
    server_version: Option<ServerVersion>,
    reflectors: ReflectorManager,
}

impl ClusterSession {
    /// Connect to `context` (or the merged `current-context`) with default options.
    pub async fn connect(kubeconfigs: &Kubeconfigs, context: Option<&str>) -> Result<Self> {
        Self::connect_with(kubeconfigs, context, &ConnectOptions::default()).await
    }

    /// Connect with explicit [`ConnectOptions`]. Never blocks the runtime thread:
    /// file I/O and TLS setup run on the blocking pool and every step is bounded
    /// by `opts.timeout`.
    pub async fn connect_with(
        kubeconfigs: &Kubeconfigs,
        context: Option<&str>,
        opts: &ConnectOptions,
    ) -> Result<Self> {
        let name = match context.or_else(|| kubeconfigs.current_context()) {
            Some(n) => n.to_owned(),
            None => return Err(Error::NoContext),
        };
        if kubeconfigs.context(&name).is_none() {
            return Err(Error::ContextNotFound(name));
        }
        let options = KubeConfigOptions {
            context: Some(name.clone()),
            ..KubeConfigOptions::default()
        };
        let kubeconfig = kubeconfigs.merged().clone();
        let mut config = with_timeout(
            "loading kubeconfig",
            opts.timeout,
            kube::Config::from_custom_kubeconfig(kubeconfig, &options),
        )
        .await?
        .map_err(Error::Kubeconfig)?;
        config.connect_timeout = Some(opts.timeout);
        let default_namespace = config.default_namespace.clone();
        let client = with_timeout(
            "building client",
            opts.timeout,
            tokio::task::spawn_blocking(move || Client::try_from(config)),
        )
        .await?
        .map_err(|e| Error::Discovery(format!("client builder task failed: {e}")))??;
        Self::finish(client, Some(name), default_namespace, opts).await
    }

    /// Wrap an existing client without contacting the server (tests use
    /// `k9rs-testkit`'s mock client). The default namespace is the client's.
    pub fn from_client(client: kube::Client) -> Self {
        let default_namespace = client.default_namespace().to_owned();
        Self {
            reflectors: ReflectorManager::new(client.clone(), ReflectorConfig::default()),
            client,
            context: None,
            default_namespace,
            server_version: None,
        }
    }

    /// Like [`from_client`](Self::from_client) but also fetches `/version`, bounded
    /// by `opts.timeout`.
    pub async fn from_client_probed(client: kube::Client, opts: &ConnectOptions) -> Result<Self> {
        let ns = client.default_namespace().to_owned();
        Self::finish(client, None, ns, opts).await
    }

    async fn finish(
        client: Client,
        context: Option<String>,
        default_namespace: String,
        opts: &ConnectOptions,
    ) -> Result<Self> {
        let info = with_timeout(
            "querying /version",
            opts.timeout,
            client.apiserver_version(),
        )
        .await??;
        Ok(Self {
            reflectors: ReflectorManager::new(client.clone(), opts.reflector.clone()),
            client,
            context,
            default_namespace,
            server_version: Some(ServerVersion {
                git_version: info.git_version,
                major: info.major,
                minor: info.minor,
                platform: info.platform,
            }),
        })
    }

    /// The underlying client.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Name of the kubeconfig context, when connected through [`connect`](Self::connect).
    pub fn context_name(&self) -> Option<&str> {
        self.context.as_deref()
    }

    /// The context's default namespace (`default` when unset).
    pub fn default_namespace(&self) -> &str {
        &self.default_namespace
    }

    /// Server version, when the session probed `/version`.
    pub fn server_version(&self) -> Option<&ServerVersion> {
        self.server_version.as_ref()
    }

    /// The shared watch manager of this session.
    pub fn reflectors(&self) -> &ReflectorManager {
        &self.reflectors
    }

    /// Start a dedicated (unshared) watch of `gvr` in `scope`. Prefer
    /// [`ReflectorManager::subscribe`], which shares one watch between views.
    pub fn subscribe(&self, gvr: &Gvr, scope: &Scope) -> Subscription {
        let (tx, rx) = mpsc::channel(1024);
        let api = dynamic_api(self.client.clone(), gvr, scope);
        let task = tokio::spawn(async move {
            let _ = tx.send(WatchEvent::Status(ConnState::Connecting)).await;
            let stream = watcher(api, watcher::Config::default()).default_backoff();
            futures::pin_mut!(stream);
            let mut failures = 0u32;
            while let Some(item) = stream.next().await {
                let event = match item {
                    Ok(ev) => {
                        failures = 0;
                        convert_event(ev)
                    }
                    Err(e) => {
                        failures += 1;
                        tracing::warn!(error = %e, "watch error");
                        WatchEvent::Status(ConnState::Reconnecting { attempt: failures })
                    }
                };
                if tx.send(event).await.is_err() {
                    break; // subscriber gone
                }
            }
        });
        Subscription { rx, task }
    }
}

/// A live dedicated watch. Dropping it cancels the underlying task.
pub struct Subscription {
    /// Events in order. Closed when the watch ends.
    pub rx: mpsc::Receiver<WatchEvent>,
    task: JoinHandle<()>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn with_timeout<T>(
    what: &'static str,
    after: Duration,
    fut: impl std::future::Future<Output = T>,
) -> Result<T> {
    tokio::time::timeout(after, fut)
        .await
        .map_err(|_| Error::Timeout { what, after })
}
