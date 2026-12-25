//! [`ClusterSession`]: one connection to one cluster context.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use k9rs_core::{ConnState, Gvr, Scope, WatchEvent};
use kube::Client;
use kube::config::{ExecInteractiveMode, KubeConfigOptions, Kubeconfig};
use kube::runtime::{WatchStreamExt, watcher};
use tokio::sync::mpsc;
use tokio::sync::oneshot::error::TryRecvError;
use tokio::task::JoinHandle;

use crate::error::{Error, Result};
use crate::kubeconfig::Kubeconfigs;
use crate::reflector::{ReflectorConfig, ReflectorManager};
use crate::swap::{ClientSwapper, is_auth_error};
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

/// Runs a blocking job while the job owns the real terminal (the UI is
/// suspended), and completes when it has run, or when the user has given up on
/// it (the job may then still be running).
pub type TerminalGate =
    Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()> + Send + Sync>;

/// Options for [`ClusterSession::connect_with`].
#[derive(Clone)]
pub struct ConnectOptions {
    /// Deadline for every step of connecting (client construction, credential
    /// plugins, the `/version` request). Default 10 s.
    pub timeout: Duration,
    /// Settings of the session's [`ReflectorManager`].
    pub reflector: ReflectorConfig,
    /// How to hand the terminal to an exec credential plugin that needs input
    /// (MFA codes, passwords). `None`: plugins are never given a terminal,
    /// unless their `interactiveMode` is `Always`.
    pub terminal: Option<TerminalGate>,
    /// HTTP or SOCKS5 proxy for the API server (`http://…`, `socks5://…`),
    /// replacing the kubeconfig's `proxy-url` and the environment's.
    pub proxy_url: Option<http::Uri>,
    /// Deadline for every later request (`None`: no limit): its headers and,
    /// for anything but a watch, a followed log or an upgraded stream, its body.
    pub request_timeout: Option<Duration>,
}

impl std::fmt::Debug for ConnectOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("timeout", &self.timeout)
            .field("reflector", &self.reflector)
            .field("terminal", &self.terminal.is_some())
            .field("request_timeout", &self.request_timeout)
            .field("proxy_url", &self.proxy_url.as_ref().map(http::Uri::host))
            .finish()
    }
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            reflector: ReflectorConfig::default(),
            terminal: None,
            proxy_url: None,
            request_timeout: None,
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
    swapper: Option<ClientSwapper>,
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
        let (client, default_namespace) = build_client(kubeconfigs, &name, opts).await?;
        let (client, swapper) = ClientSwapper::wrap(client, opts.request_timeout);
        let mut session = Self::finish(client, Some(name), default_namespace, opts).await?;
        session.swapper = Some(swapper);
        Ok(session)
    }

    /// Build a new client from `kubeconfigs` for this session's context and put
    /// it behind the existing one. Watches, streams and forwards carry on; their
    /// next request uses the new credentials.
    ///
    /// # Errors
    /// The new client cannot be built (the old one stays in use), or the session
    /// was not made by [`connect`](Self::connect).
    pub async fn reload_credentials(
        &self,
        kubeconfigs: &Kubeconfigs,
        opts: &ConnectOptions,
    ) -> Result<()> {
        let (Some(name), Some(swapper)) = (&self.context, &self.swapper) else {
            return Err(Error::NoContext);
        };
        let (client, _) = build_client(kubeconfigs, name, opts).await?;
        swapper.replace(client);
        Ok(())
    }

    /// Counts requests that failed for lack of credentials; `None` for sessions
    /// not made by [`connect`](Self::connect).
    pub fn auth_failures(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.swapper.as_ref().map(ClientSwapper::auth_failures)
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
            swapper: None,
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
            swapper: None,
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

impl Subscription {
    pub(crate) fn new(rx: mpsc::Receiver<WatchEvent>, task: JoinHandle<()>) -> Self {
        Self { rx, task }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The client of `context`, and its default namespace.
///
/// Exec credential plugins are first run without a terminal, so they cannot
/// scribble over the UI or swallow keys. If that fails (or the plugin's
/// `interactiveMode` is `Always`) and there is a [`TerminalGate`], the plugin
/// runs again with the terminal, then once more quietly so that later token
/// refreshes do not grab it; plugins that cache nothing keep the interactive
/// client.
async fn build_client(
    kubeconfigs: &Kubeconfigs,
    context: &str,
    opts: &ConnectOptions,
) -> Result<(Client, String)> {
    let mode = kubeconfigs.exec_mode(context);
    let may_prompt = matches!(
        mode,
        Some(ExecInteractiveMode::IfAvailable | ExecInteractiveMode::Always)
    );
    let Some(gate) = opts.terminal.as_ref().filter(|_| may_prompt) else {
        let kubeconfig = if mode == Some(ExecInteractiveMode::IfAvailable) {
            kubeconfigs.non_interactive()
        } else {
            kubeconfigs.merged().clone()
        };
        return quiet_client(kubeconfig, context, opts).await;
    };
    if mode == Some(ExecInteractiveMode::IfAvailable) {
        match quiet_client(kubeconfigs.non_interactive(), context, opts).await {
            Err(Error::Connect(e)) if is_auth_error(&e) => {
                tracing::info!(error = %e, "credential plugin needs the terminal");
            }
            done => return done,
        }
    }
    let config = load_config(kubeconfigs.merged().clone(), context, opts).await?;
    let default_namespace = config.default_namespace.clone();
    let (done, wait) = tokio::sync::oneshot::channel();
    gate(Box::new(move || {
        eprintln!("k9rs: running the credential plugin of this context…");
        // Building the client runs the plugin, attached to this terminal.
        let _ = done.send(Client::try_from(config));
    }))
    .await;
    // The gate is done: a job that has not answered by now is not waited for.
    let mut wait = wait;
    let interactive = wait
        .try_recv()
        .map_err(|e| match e {
            TryRecvError::Empty => Error::Discovery("the credential plugin was interrupted".into()),
            TryRecvError::Closed => Error::Discovery("the credential plugin did not run".into()),
        })?
        .map_err(Error::CredentialPlugin)?;
    match quiet_client(kubeconfigs.non_interactive(), context, opts).await {
        Ok(quiet) => Ok(quiet),
        Err(_) => Ok((interactive, default_namespace)),
    }
}

async fn load_config(
    kubeconfig: Kubeconfig,
    context: &str,
    opts: &ConnectOptions,
) -> Result<kube::Config> {
    let options = KubeConfigOptions {
        context: Some(context.to_owned()),
        ..KubeConfigOptions::default()
    };
    let mut config = with_timeout(
        "loading kubeconfig",
        opts.timeout,
        kube::Config::from_custom_kubeconfig(kubeconfig, &options),
    )
    .await?
    .map_err(Error::Kubeconfig)?;
    config.connect_timeout = Some(opts.timeout);
    if let Some(proxy) = &opts.proxy_url {
        config.proxy_url = Some(proxy.clone());
    }
    Ok(config)
}

async fn quiet_client(
    kubeconfig: Kubeconfig,
    context: &str,
    opts: &ConnectOptions,
) -> Result<(Client, String)> {
    let config = load_config(kubeconfig, context, opts).await?;
    let default_namespace = config.default_namespace.clone();
    let client = with_timeout(
        "building client",
        opts.timeout,
        tokio::task::spawn_blocking(move || Client::try_from(config)),
    )
    .await?
    .map_err(|e| Error::Discovery(format!("client builder task failed: {e}")))??;
    Ok((client, default_namespace))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_proxy_option_wins_over_the_kubeconfig() {
        let kubeconfig = Kubeconfig::from_yaml(
            "apiVersion: v1\nkind: Config\nclusters:\n- name: c\n  cluster:\n    \
             server: https://c.example:6443\n    proxy-url: http://old:3128\nusers:\n- name: u\n  \
             user: {}\ncontexts:\n- name: x\n  context: {cluster: c, user: u}\n",
        )
        .unwrap();
        let mut opts = ConnectOptions::default();
        let config = load_config(kubeconfig.clone(), "x", &opts).await.unwrap();
        assert_eq!(config.proxy_url.unwrap(), "http://old:3128");
        opts.proxy_url = Some("socks5://127.0.0.1:1080".parse().unwrap());
        let config = load_config(kubeconfig, "x", &opts).await.unwrap();
        assert_eq!(config.proxy_url.unwrap(), "socks5://127.0.0.1:1080");
    }

    /// Without kube's `oidc` feature the expired `id-token` would be sent as it is.
    #[tokio::test]
    async fn an_expired_oidc_token_is_not_sent_but_refreshed() {
        // Header and `{"exp": 0}`, unsigned.
        let kubeconfig = Kubeconfig::from_yaml(
            "apiVersion: v1\nkind: Config\nclusters:\n- name: c\n  cluster: \
             {server: 'http://127.0.0.1:1'}\nusers:\n- name: u\n  user:\n    auth-provider:\n      \
             name: oidc\n      config:\n        id-token: eyJhbGciOiJub25lIn0.eyJleHAiOjB9.c2ln\n\
             contexts:\n- name: x\n  context: {cluster: c, user: u}\n",
        )
        .unwrap();
        let opts = ConnectOptions::default();
        let error = match quiet_client(kubeconfig, "x", &opts).await {
            Ok((client, _)) => client.apiserver_version().await.unwrap_err().to_string(),
            Err(e) => e.to_string(),
        };
        assert!(error.to_lowercase().contains("oidc"), "{error}");
    }
}
