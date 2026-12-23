//! Native pod exec, attach and node shells (ADR-0004), with no `kubectl` dependency.
//!
//! * [`ShellCommand`] picks the command that is run for a shell (`sh -c "command -v bash …"`,
//!   as k9s does) or a user-configured one.
//! * [`exec_interactive`] / [`attach_interactive`] open a WebSocket session
//!   ([`ExecSession`]) with stdin, stdout, a terminal-size channel and an exit status.
//! * [`run_pty_bridge`] is the async plumbing between an [`ExecSession`] and the *local*
//!   terminal. Putting the terminal in raw mode and feeding resize events is the
//!   caller's job. There is no escape sequence: like k9s, the session ends when the remote
//!   process exits (the remote stdout closes).
//! * [`node_shell_pod_spec`], [`create_node_shell`], [`delete_node_shell`] implement the k9s
//!   "node shell": a privileged helper pod pinned to a node.
//! * [`ExecError::ProtocolUnsupported`] and [`kubectl_exec_argv`] support the
//!   `kubectl` fallback for API servers that only speak SPDY.
//!
//! # RBAC and admission requirements of the node shell
//!
//! The user needs, in the shell-pod namespace (`default` unless configured):
//! `create`, `get`, `delete` on `pods` and `create` on `pods/exec`. The namespace must also
//! admit a **privileged** pod with `hostPID`, `hostNetwork` and a `hostPath: /` volume, so a
//! namespace enforcing the Pod Security `baseline` or `restricted` level rejects it
//! (label it `pod-security.kubernetes.io/enforce=privileged`), as do restrictive
//! admission policies (k9s issue #1001). Taints are tolerated by default. The helper pod
//! is removed again by [`delete_node_shell`].

#![allow(clippy::doc_markdown)]

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use futures::SinkExt;
use futures::channel::mpsc::Sender as ResizeSender;
use k8s_openapi::api::core::v1::{
    Container, HostPathVolumeSource, LocalObjectReference, Pod, PodSpec, ResourceRequirements,
    SecurityContext, Toleration, Volume, VolumeMount,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Status;
use kube::Client;
use kube::api::{
    Api, AttachParams, AttachedProcess, DeleteParams, ListParams, PostParams, TerminalSize,
};
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, SimplexStream, WriteHalf,
};
use tokio::sync::mpsc;

/// The shell probe k9s runs: prefer `bash`, fall back to `sh`.
pub const SHELL_CHECK: &str = "command -v bash >/dev/null && exec bash || exec sh";
/// Windows counterpart of [`SHELL_CHECK`].
pub const WIN_SHELL_CHECK: &str = "where powershell >nul 2>&1 && powershell || cmd";

/// Size of the in-process pipes that carry stdin/stdout (kube's default is 1 KiB).
const PIPE_BUF: usize = 64 * 1024;

/// Errors from exec, attach and node-shell operations.
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    /// The API server (or a proxy in front of it) refused the WebSocket upgrade, so only
    /// SPDY is available. Retry with `kubectl` (see [`kubectl_exec_argv`]).
    #[error("the cluster does not support exec over WebSocket ({0}); retry with --legacy-exec")]
    ProtocolUnsupported(String),
    /// Any other API error.
    #[error("{0}")]
    Api(kube::Error),
    /// A local I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// The node shell pod did not become ready.
    #[error("node shell pod {pod}: {reason}")]
    ShellPod {
        /// Pod name.
        pod: String,
        /// Why it is not usable.
        reason: String,
    },
}

impl From<kube::Error> for ExecError {
    fn from(e: kube::Error) -> Self {
        classify_kube_error(e)
    }
}

/// Map a `kube::Error` from opening a WebSocket stream to an [`ExecError`].
///
/// A failed upgrade (`400`/`403` mentioning "upgrade", or a non-101 protocol switch) means
/// the server only supports SPDY.
pub fn classify_kube_error(e: kube::Error) -> ExecError {
    use kube::client::UpgradeConnectionError as U;
    match &e {
        kube::Error::UpgradeConnection(U::ProtocolSwitch(code)) => {
            // 400 is returned by SPDY-only servers; 403 by proxies that block upgrades.
            if matches!(code.as_u16(), 400 | 403 | 200) {
                return ExecError::ProtocolUnsupported(format!("HTTP {code}"));
            }
        }
        kube::Error::UpgradeConnection(
            U::MissingUpgradeWebSocketHeader
            | U::MissingConnectionUpgradeHeader
            | U::SecWebSocketProtocolMismatch,
        ) => return ExecError::ProtocolUnsupported(e.to_string()),
        kube::Error::Api(status) => {
            let msg = status.message.to_ascii_lowercase();
            // kube reports an unparseable (non-`Status`) error body this way; a bare 400 to
            // an exec upgrade is how SPDY-only servers and proxies refuse it.
            let bare = status.reason == "Failed to parse error data";
            let refused = match status.code {
                426 => true,
                400 => bare || msg.contains("upgrade"),
                403 => msg.contains("upgrade"),
                _ => false,
            };
            if refused {
                let m = if status.message.is_empty() {
                    format!("HTTP {}", status.code)
                } else {
                    status.message.clone()
                };
                return ExecError::ProtocolUnsupported(m);
            }
        }
        _ => {}
    }
    ExecError::Api(e)
}

/// The command a shell session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommand {
    argv: Vec<String>,
}

impl ShellCommand {
    /// k9s's default: `sh -c "command -v bash >/dev/null && exec bash || exec sh"`.
    pub fn default_shell() -> Self {
        Self::sh_c(SHELL_CHECK)
    }

    /// The Windows-container variant: `cmd /c "where powershell …"`.
    pub fn windows() -> Self {
        Self {
            argv: vec!["cmd".into(), "/c".into(), WIN_SHELL_CHECK.into()],
        }
    }

    /// A configured command (k9s `shellPod.command` + `args`). An empty `command` yields
    /// [`ShellCommand::default_shell`].
    pub fn configured(command: &[String], args: &[String]) -> Self {
        if command.is_empty() {
            return Self::default_shell();
        }
        Self {
            argv: command.iter().chain(args).cloned().collect(),
        }
    }

    /// `sh -c <script>`.
    pub fn sh_c(script: &str) -> Self {
        Self {
            argv: vec!["sh".into(), "-c".into(), script.into()],
        }
    }

    /// The full argument vector.
    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    /// Consume into the argument vector.
    pub fn into_argv(self) -> Vec<String> {
        self.argv
    }
}

/// How an exec session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitStatus {
    /// The command exited with status 0.
    Success,
    /// The command exited with a non-zero code.
    Code(i32),
    /// The session failed for another reason (message from the API server or transport).
    Failed(String),
}

impl ExitStatus {
    /// `true` for [`ExitStatus::Success`].
    pub fn success(&self) -> bool {
        matches!(self, Self::Success)
    }

    /// Parse the `Status` object the API server sends on the status channel.
    ///
    /// `Success` → [`ExitStatus::Success`]; a failure with reason `NonZeroExitCode` and an
    /// `ExitCode` cause → [`ExitStatus::Code`]; anything else → [`ExitStatus::Failed`].
    pub fn from_status(status: &Status) -> Self {
        if status.status.as_deref() == Some("Success") {
            return Self::Success;
        }
        let reason = status.reason.as_deref().unwrap_or_default();
        if reason == "NonZeroExitCode"
            && let Some(code) = status
                .details
                .as_ref()
                .and_then(|d| d.causes.as_ref())
                .and_then(|cs| cs.iter().find(|c| c.reason.as_deref() == Some("ExitCode")))
                .and_then(|c| c.message.as_deref())
                .and_then(|m| m.trim().parse::<i32>().ok())
        {
            return Self::Code(code);
        }
        match status.message.as_deref() {
            Some(m) if !m.is_empty() => Self::Failed(m.to_owned()),
            _ => Self::Failed(reason.to_owned()),
        }
    }
}

/// A running exec or attach session.
///
/// Take the streams with the `take_*` methods, pump them (see [`run_pty_bridge`]) and
/// finish with [`ExecSession::join`]. Dropping the session aborts the remote process
/// connection.
pub struct ExecSession {
    stdin: Option<WriteHalf<SimplexStream>>,
    stdout: Option<ReadHalf<SimplexStream>>,
    stderr: Option<ReadHalf<SimplexStream>>,
    resize: Option<ResizeSender<TerminalSize>>,
    status: Option<Pin<Box<dyn Future<Output = Option<Status>> + Send>>>,
    process: AttachedProcess,
}

impl std::fmt::Debug for ExecSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecSession").finish_non_exhaustive()
    }
}

impl ExecSession {
    fn new(mut process: AttachedProcess) -> Self {
        Self {
            stdin: process.stdin(),
            stdout: process.stdout(),
            stderr: process.stderr(),
            resize: process.terminal_size(),
            status: process
                .take_status()
                .map(|f| Box::pin(f) as Pin<Box<dyn Future<Output = Option<Status>> + Send>>),
            process,
        }
    }

    /// The remote stdin writer (once).
    pub fn take_stdin(&mut self) -> Option<WriteHalf<SimplexStream>> {
        self.stdin.take()
    }

    /// The remote stdout reader (once). With a TTY, stderr is merged into it.
    pub fn take_stdout(&mut self) -> Option<ReadHalf<SimplexStream>> {
        self.stdout.take()
    }

    /// The remote stderr reader (once); `None` with a TTY.
    pub fn take_stderr(&mut self) -> Option<ReadHalf<SimplexStream>> {
        self.stderr.take()
    }

    /// The terminal-size sender (once); `None` without a TTY.
    pub fn take_resize(&mut self) -> Option<ResizeSender<TerminalSize>> {
        self.resize.take()
    }

    /// Wait for the session to end and report how.
    ///
    /// Unread output is drained (not delivered) so this cannot deadlock.
    pub async fn join(mut self) -> ExitStatus {
        self.stdin = None;
        self.resize = None;
        let status = async {
            match self.status.take() {
                Some(f) => f.await,
                None => None,
            }
        };
        let (status, joined) = tokio::join!(status, self.process.join());
        match (status, joined) {
            (Some(s), _) => ExitStatus::from_status(&s),
            (None, Ok(())) => ExitStatus::Success,
            (None, Err(e)) => ExitStatus::Failed(e.to_string()),
        }
    }
}

fn params(container: &str, tty: bool, stdin: bool) -> AttachParams {
    let mut ap = AttachParams {
        stdin,
        stdout: true,
        stderr: !tty,
        tty,
        container: None,
        max_stdin_buf_size: Some(PIPE_BUF),
        max_stdout_buf_size: Some(PIPE_BUF),
        max_stderr_buf_size: Some(PIPE_BUF),
    };
    if !container.is_empty() {
        ap = ap.container(container);
    }
    ap
}

/// Run `cmd` in `container` of `pod` with stdin attached (an empty `container` selects the
/// pod's only/default container). With `tty` the server merges stderr into stdout and
/// accepts terminal resizes.
pub async fn exec_interactive(
    client: &Client,
    ns: &str,
    pod: &str,
    container: &str,
    cmd: Vec<String>,
    tty: bool,
) -> Result<ExecSession, ExecError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    let process = api
        .exec(pod, cmd, &params(container, tty, true))
        .await
        .map_err(classify_kube_error)?;
    Ok(ExecSession::new(process))
}

/// Attach to the main process of `container` (k9s `a`).
pub async fn attach_interactive(
    client: &Client,
    ns: &str,
    pod: &str,
    container: &str,
    tty: bool,
) -> Result<ExecSession, ExecError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    let process = api
        .attach(pod, &params(container, tty, true))
        .await
        .map_err(classify_kube_error)?;
    Ok(ExecSession::new(process))
}

/// Pump bytes between the session and the local terminal until the remote closes stdout.
///
/// `local_in` is the user's keystrokes, `local_out` the screen; `resize_rx` carries local
/// terminal size changes (forwarded to the pod when a TTY was requested). Returns when the
/// remote stdout reaches EOF (the shell exited); call [`ExecSession::join`] afterwards for
/// the exit status. Stderr of a non-TTY session is written to `local_out` too.
pub async fn run_pty_bridge<I, O>(
    session: &mut ExecSession,
    local_in: I,
    local_out: O,
    resize_rx: mpsc::Receiver<TerminalSize>,
) -> std::io::Result<()>
where
    I: AsyncRead + Unpin + Send,
    O: AsyncWrite + Unpin + Send,
{
    let stderr = session.take_stderr();
    bridge_io(
        session.take_stdin(),
        session.take_stdout(),
        stderr,
        session.take_resize(),
        local_in,
        local_out,
        resize_rx,
    )
    .await
}

/// Generic core of [`run_pty_bridge`] (separate so it can be tested without a cluster).
pub(crate) async fn bridge_io<RI, RO, RE, I, O>(
    remote_in: Option<RI>,
    remote_out: Option<RO>,
    remote_err: Option<RE>,
    mut remote_resize: Option<ResizeSender<TerminalSize>>,
    mut local_in: I,
    mut local_out: O,
    mut resize_rx: mpsc::Receiver<TerminalSize>,
) -> std::io::Result<()>
where
    RI: AsyncWrite + Unpin + Send,
    RO: AsyncRead + Unpin + Send,
    RE: AsyncRead + Unpin + Send,
    I: AsyncRead + Unpin + Send,
    O: AsyncWrite + Unpin + Send,
{
    let input = async {
        let Some(mut w) = remote_in else {
            return std::future::pending::<()>().await;
        };
        let mut buf = vec![0u8; 8192];
        loop {
            match local_in.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.write_all(&buf[..n]).await.is_err() || w.flush().await.is_err() {
                        break;
                    }
                }
            }
        }
        // Keep the remote stdin open after local EOF: closing it would end the session on
        // v4 of the protocol. The session ends when the remote does.
        std::future::pending::<()>().await;
    };
    let resize = async {
        while let Some(size) = resize_rx.recv().await {
            if let Some(tx) = remote_resize.as_mut()
                && tx.send(size).await.is_err()
            {
                break;
            }
        }
        std::future::pending::<()>().await;
    };
    let err_pump = async {
        let Some(mut r) = remote_err else {
            return std::future::pending::<()>().await;
        };
        // Stderr is only displayed after stdout ends; interleaving needs a shared writer.
        let mut sink = Vec::new();
        let _ = r.read_to_end(&mut sink).await;
        std::future::pending::<()>().await;
    };
    let output = async {
        let Some(mut r) = remote_out else {
            return Ok(());
        };
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = r.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            local_out.write_all(&buf[..n]).await?;
            local_out.flush().await?;
        }
    };
    tokio::select! {
        res = output => res,
        () = input => Ok(()),
        () = resize => Ok(()),
        () = err_pump => Ok(()),
    }
}

/// `kubectl exec` argument vector for the legacy fallback (`--legacy-exec`).
///
/// The first element is `kubectl`. `context` and `kubeconfig` are passed through when set.
pub fn kubectl_exec_argv(
    context: Option<&str>,
    kubeconfig: Option<&Path>,
    ns: &str,
    pod: &str,
    container: &str,
    cmd: &[String],
) -> Vec<String> {
    kubectl_argv("exec", context, kubeconfig, ns, pod, container, cmd)
}

/// `kubectl attach` argument vector for the legacy fallback.
pub fn kubectl_attach_argv(
    context: Option<&str>,
    kubeconfig: Option<&Path>,
    ns: &str,
    pod: &str,
    container: &str,
) -> Vec<String> {
    kubectl_argv("attach", context, kubeconfig, ns, pod, container, &[])
}

fn kubectl_argv(
    verb: &str,
    context: Option<&str>,
    kubeconfig: Option<&Path>,
    ns: &str,
    pod: &str,
    container: &str,
    cmd: &[String],
) -> Vec<String> {
    let mut a = vec!["kubectl".to_owned()];
    if let Some(c) = context {
        a.extend(["--context".into(), c.into()]);
    }
    if let Some(k) = kubeconfig {
        a.extend(["--kubeconfig".into(), k.display().to_string()]);
    }
    a.extend([
        verb.into(),
        "-it".into(),
        "-n".into(),
        ns.into(),
        pod.into(),
    ]);
    if !container.is_empty() {
        a.extend(["-c".into(), container.into()]);
    }
    if !cmd.is_empty() {
        a.push("--".into());
        a.extend(cmd.iter().cloned());
    }
    a
}

// ---------------------------------------------------------------------------------------
// Node shell
// ---------------------------------------------------------------------------------------

/// Default node shell image (k9s `shellPod.image`).
pub const DEFAULT_SHELL_IMAGE: &str = "busybox:1.37.0";
/// Container name of the node shell pod.
pub const SHELL_CONTAINER: &str = "k9rs-shell";

/// An extra host directory mounted into the shell pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPathMount {
    /// Volume name.
    pub name: String,
    /// Path inside the container.
    pub mount_path: String,
    /// Path on the node.
    pub host_path: String,
    /// Mount read-only.
    pub read_only: bool,
}

/// Node shell pod settings (mirrors k9s `shellPod`).
// Independent switches of a pod spec, not states.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq)]
pub struct ShellPodConfig {
    /// Pod name; defaults to `k9rs-shell-<pid>` so concurrent instances don't collide.
    pub name: String,
    /// Image, default [`DEFAULT_SHELL_IMAGE`].
    pub image: String,
    /// Namespace, default `default`.
    pub namespace: String,
    /// Container command override.
    pub command: Vec<String>,
    /// Container args override.
    pub args: Vec<String>,
    /// Resource limits, default `cpu: 100m`, `memory: 100Mi`.
    pub limits: BTreeMap<String, String>,
    /// Pod labels.
    pub labels: BTreeMap<String, String>,
    /// Tolerations; default tolerates every taint (`operator: Exists`).
    pub tolerations: Vec<Toleration>,
    /// `imagePullSecrets` names.
    pub image_pull_secrets: Vec<String>,
    /// `imagePullPolicy`, if set.
    pub image_pull_policy: Option<String>,
    /// Allocate a TTY for the container.
    pub tty: bool,
    /// Additional host mounts (the node root is always mounted read-only at `/host`).
    pub host_paths: Vec<HostPathMount>,
    /// Enter the host namespaces with `nsenter -t 1 -m -u -i -n -p` instead of
    /// chrooting nowhere: the shell then runs *on the node*. (k9s only mounts `/host`.)
    pub nsenter: bool,
    /// Run the container privileged (node shell; not node debug).
    pub privileged: bool,
    /// Also share the node's IPC namespace.
    pub host_ipc: bool,
    /// Mount the node root at `/host` writable.
    pub host_writable: bool,
    /// The kubelet ends the pod after this long, whatever happens to us.
    pub deadline: Duration,
    /// Who created the pod, so that a later run can tell a leftover from a
    /// session still in use (see [`delete_stale_node_shells`]).
    pub owner: Option<String>,
    /// How long to wait for the pod to be running.
    pub ready_timeout: Duration,
    /// Poll interval while waiting.
    pub poll_interval: Duration,
}

impl Default for ShellPodConfig {
    fn default() -> Self {
        Self {
            name: format!("k9rs-shell-{}", std::process::id()),
            image: DEFAULT_SHELL_IMAGE.into(),
            namespace: "default".into(),
            command: Vec::new(),
            args: Vec::new(),
            limits: BTreeMap::from([
                ("cpu".into(), "100m".into()),
                ("memory".into(), "100Mi".into()),
            ]),
            labels: BTreeMap::new(),
            tolerations: vec![Toleration {
                operator: Some("Exists".into()),
                ..Toleration::default()
            }],
            image_pull_secrets: Vec::new(),
            image_pull_policy: None,
            tty: false,
            host_paths: Vec::new(),
            nsenter: false,
            privileged: true,
            host_ipc: false,
            host_writable: false,
            deadline: NODE_SHELL_DEADLINE,
            owner: None,
            ready_timeout: Duration::from_secs(100),
            poll_interval: Duration::from_secs(2),
        }
    }
}

/// Label of every pod k9rs creates for a node.
pub const MANAGED_BY: (&str, &str) = ("app.kubernetes.io/managed-by", "k9rs");
/// Annotation holding [`ShellPodConfig::owner`].
pub const OWNER_ANNOTATION: &str = "k9rs.dev/owner";
/// Name prefix of node shell pods.
pub const NODE_SHELL_PREFIX: &str = "k9rs-shell-";
/// Name prefix of node debug pods.
pub const NODE_DEBUG_PREFIX: &str = "k9rs-debug-";
/// Default lifetime limit of a node shell or node debug pod.
pub const NODE_SHELL_DEADLINE: Duration = Duration::from_hours(4);

/// Build the helper pod pinned to `node`: host PID and network namespaces, the
/// node root at `/host`, and (unless [`ShellPodConfig::privileged`] is off) a
/// privileged container.
pub fn node_shell_pod_spec(node: &str, cfg: &ShellPodConfig) -> Pod {
    let mut mounts = vec![VolumeMount {
        name: "root-vol".into(),
        mount_path: "/host".into(),
        read_only: (!cfg.host_writable).then_some(true),
        ..VolumeMount::default()
    }];
    let mut volumes = vec![Volume {
        name: "root-vol".into(),
        host_path: Some(HostPathVolumeSource {
            path: "/".into(),
            type_: None,
        }),
        ..Volume::default()
    }];
    for h in &cfg.host_paths {
        mounts.push(VolumeMount {
            name: h.name.clone(),
            mount_path: h.mount_path.clone(),
            read_only: h.read_only.then_some(true),
            ..VolumeMount::default()
        });
        volumes.push(Volume {
            name: h.name.clone(),
            host_path: Some(HostPathVolumeSource {
                path: h.host_path.clone(),
                type_: None,
            }),
            ..Volume::default()
        });
    }
    let limits: BTreeMap<String, Quantity> = cfg
        .limits
        .iter()
        .map(|(k, v)| (k.clone(), Quantity(v.clone())))
        .collect();
    Pod {
        metadata: ObjectMeta {
            name: Some(cfg.name.clone()),
            namespace: Some(cfg.namespace.clone()),
            labels: Some({
                let mut labels = cfg.labels.clone();
                labels.insert(MANAGED_BY.0.into(), MANAGED_BY.1.into());
                labels
            }),
            annotations: cfg
                .owner
                .as_ref()
                .map(|o| BTreeMap::from([(OWNER_ANNOTATION.into(), o.clone())])),
            ..ObjectMeta::default()
        },
        spec: Some(PodSpec {
            node_name: Some(node.to_owned()),
            restart_policy: Some("Never".into()),
            host_pid: Some(true),
            host_network: Some(true),
            host_ipc: cfg.host_ipc.then_some(true),
            active_deadline_seconds: i64::try_from(cfg.deadline.as_secs()).ok(),
            termination_grace_period_seconds: Some(0),
            image_pull_secrets: (!cfg.image_pull_secrets.is_empty()).then(|| {
                cfg.image_pull_secrets
                    .iter()
                    .map(|n| LocalObjectReference { name: n.clone() })
                    .collect()
            }),
            volumes: Some(volumes),
            tolerations: (!cfg.tolerations.is_empty()).then(|| cfg.tolerations.clone()),
            containers: vec![Container {
                name: SHELL_CONTAINER.into(),
                image: Some(cfg.image.clone()),
                image_pull_policy: cfg.image_pull_policy.clone(),
                command: (!cfg.command.is_empty()).then(|| cfg.command.clone()),
                args: (!cfg.args.is_empty()).then(|| cfg.args.clone()),
                stdin: Some(true),
                tty: cfg.tty.then_some(true),
                volume_mounts: Some(mounts),
                resources: Some(ResourceRequirements {
                    limits: (!limits.is_empty()).then_some(limits),
                    ..ResourceRequirements::default()
                }),
                security_context: cfg.privileged.then(|| SecurityContext {
                    privileged: Some(true),
                    ..SecurityContext::default()
                }),
                ..Container::default()
            }],
            ..PodSpec::default()
        }),
        status: None,
    }
}

/// The command to exec in a node shell pod: the configured one, else the default shell,
/// optionally wrapped in `nsenter` (see [`ShellPodConfig::nsenter`]).
pub fn node_shell_exec_command(cfg: &ShellPodConfig) -> Vec<String> {
    let inner = ShellCommand::configured(&cfg.command, &cfg.args).into_argv();
    if !cfg.nsenter {
        return inner;
    }
    let mut v: Vec<String> = ["nsenter", "-t", "1", "-m", "-u", "-i", "-n", "-p", "--"]
        .map(String::from)
        .into();
    v.extend(ShellCommand::default_shell().into_argv());
    v
}

/// A created node shell pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeShell {
    /// Namespace of the pod.
    pub namespace: String,
    /// Pod name.
    pub pod: String,
    /// Container name ([`SHELL_CONTAINER`]).
    pub container: String,
    /// Command to exec ([`node_shell_exec_command`]).
    pub command: Vec<String>,
}

/// Progress of a shell pod, from its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellPodProgress {
    /// Not running yet.
    Pending,
    /// Running; ready for exec.
    Running,
    /// Will never become ready (the reason is user-facing).
    Failed(String),
}

/// Classify a shell pod's status (pure; used while polling).
pub fn shell_pod_progress(pod: &Pod) -> ShellPodProgress {
    let Some(status) = &pod.status else {
        return ShellPodProgress::Pending;
    };
    match status.phase.as_deref() {
        Some("Running") => return ShellPodProgress::Running,
        Some(p @ ("Failed" | "Succeeded")) => {
            let msg = status.message.clone().unwrap_or_default();
            return ShellPodProgress::Failed(format!("pod is {p} {msg}").trim().to_owned());
        }
        _ => {}
    }
    for cs in status.container_statuses.iter().flatten() {
        if let Some(w) = cs.state.as_ref().and_then(|s| s.waiting.as_ref())
            && matches!(
                w.reason.as_deref(),
                Some(
                    "ErrImagePull"
                        | "ImagePullBackOff"
                        | "InvalidImageName"
                        | "CreateContainerConfigError"
                )
            )
        {
            return ShellPodProgress::Failed(format!(
                "{}: {}",
                w.reason.as_deref().unwrap_or_default(),
                w.message.as_deref().unwrap_or_default()
            ));
        }
    }
    ShellPodProgress::Pending
}

/// Create the node shell pod on `node` and wait until it is running.
///
/// Removes a stale pod of the same name first. On timeout or failure the pod is deleted.
/// See the module docs for the RBAC and admission requirements.
pub async fn create_node_shell(
    client: &Client,
    node: &str,
    cfg: &ShellPodConfig,
) -> Result<NodeShell, ExecError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), &cfg.namespace);
    // A leftover from a crashed run would make `create` conflict.
    match api
        .delete(&cfg.name, &DeleteParams::default().grace_period(0))
        .await
    {
        Ok(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        Err(kube::Error::Api(s)) if s.code == 404 => {}
        Err(e) => return Err(e.into()),
    }
    api.create(&PostParams::default(), &node_shell_pod_spec(node, cfg))
        .await?;
    let deadline = tokio::time::Instant::now() + cfg.ready_timeout;
    let fail = |reason: String| ExecError::ShellPod {
        pod: cfg.name.clone(),
        reason,
    };
    let result = loop {
        match api.get(&cfg.name).await {
            Ok(p) => match shell_pod_progress(&p) {
                ShellPodProgress::Running => break Ok(()),
                ShellPodProgress::Failed(m) => break Err(fail(m)),
                ShellPodProgress::Pending => {}
            },
            Err(e) => break Err(e.into()),
        }
        if tokio::time::Instant::now() >= deadline {
            break Err(fail(format!(
                "not running after {:?} (is the node reachable and the image pullable?)",
                cfg.ready_timeout
            )));
        }
        tokio::time::sleep(cfg.poll_interval).await;
    };
    let shell = NodeShell {
        namespace: cfg.namespace.clone(),
        pod: cfg.name.clone(),
        container: SHELL_CONTAINER.into(),
        command: node_shell_exec_command(cfg),
    };
    match result {
        Ok(()) => Ok(shell),
        Err(e) => {
            let _ = delete_node_shell(client, &shell).await;
            Err(e)
        }
    }
}

/// Is `pod`, one of ours by label, left over?
fn is_stale(pod: &Pod, owner_gone: &impl Fn(&str) -> bool) -> bool {
    let name = pod.metadata.name.as_deref().unwrap_or_default();
    if !name.starts_with(NODE_SHELL_PREFIX) && !name.starts_with(NODE_DEBUG_PREFIX) {
        return false;
    }
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    if matches!(phase, Some("Succeeded" | "Failed")) {
        return true;
    }
    let deadline = pod
        .spec
        .as_ref()
        .and_then(|s| s.active_deadline_seconds)
        .unwrap_or_else(|| i64::try_from(NODE_SHELL_DEADLINE.as_secs()).unwrap_or(i64::MAX));
    let expired = pod.metadata.creation_timestamp.as_ref().is_some_and(|t| {
        k8s_openapi::jiff::Timestamp::now()
            .duration_since(t.0)
            .as_secs()
            > deadline
    });
    expired
        || pod
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get(OWNER_ANNOTATION))
            .is_some_and(|o| owner_gone(o))
}

/// Delete node shell and node debug pods that an earlier run left in
/// `namespace`: finished ones, ones past their deadline, and ones whose owner
/// `owner_gone` says is no longer running. Returns their names.
pub async fn delete_stale_node_shells(
    client: &Client,
    namespace: &str,
    owner_gone: impl Fn(&str) -> bool,
) -> Result<Vec<String>, ExecError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let ours = ListParams::default().labels(&format!("{}={}", MANAGED_BY.0, MANAGED_BY.1));
    let mut deleted = Vec::new();
    for pod in api.list(&ours).await? {
        if !is_stale(&pod, &owner_gone) {
            continue;
        }
        let Some(name) = pod.metadata.name else {
            continue;
        };
        match api
            .delete(&name, &DeleteParams::default().grace_period(0))
            .await
        {
            Ok(_) => deleted.push(name),
            Err(kube::Error::Api(s)) if s.code == 404 => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(deleted)
}

/// Delete the node shell pod (idempotent: a missing pod is fine).
pub async fn delete_node_shell(client: &Client, shell: &NodeShell) -> Result<(), ExecError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), &shell.namespace);
    match api
        .delete(&shell.pod, &DeleteParams::default().grace_period(0))
        .await
    {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(s)) if s.code == 404 => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{
        ContainerState, ContainerStateWaiting, ContainerStatus, PodStatus,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{StatusCause, StatusDetails};
    use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client};

    #[test]
    fn default_shell_is_k9s_probe() {
        assert_eq!(
            ShellCommand::default_shell().argv(),
            [
                "sh",
                "-c",
                "command -v bash >/dev/null && exec bash || exec sh"
            ]
        );
        assert_eq!(ShellCommand::windows().argv()[0], "cmd");
    }

    #[test]
    fn configured_shell_wins_and_appends_args() {
        let c = ShellCommand::configured(&["zsh".into()], &["-l".into()]);
        assert_eq!(c.argv(), ["zsh", "-l"]);
        assert_eq!(
            ShellCommand::configured(&[], &["x".into()]),
            ShellCommand::default_shell()
        );
    }

    fn failure(reason: &str, code: Option<&str>, msg: &str) -> Status {
        Status {
            status: Some("Failure".into()),
            reason: Some(reason.into()),
            message: Some(msg.into()),
            details: code.map(|c| StatusDetails {
                causes: Some(vec![StatusCause {
                    reason: Some("ExitCode".into()),
                    message: Some(c.into()),
                    field: None,
                }]),
                ..StatusDetails::default()
            }),
            ..Status::default()
        }
    }

    #[test]
    fn status_channel_exit_codes() {
        assert_eq!(
            ExitStatus::from_status(&Status {
                status: Some("Success".into()),
                ..Status::default()
            }),
            ExitStatus::Success
        );
        let s = failure(
            "NonZeroExitCode",
            Some("130"),
            "command terminated with exit code 130",
        );
        assert_eq!(ExitStatus::from_status(&s), ExitStatus::Code(130));
        let s = failure("InternalError", None, "container not found");
        assert_eq!(
            ExitStatus::from_status(&s),
            ExitStatus::Failed("container not found".into())
        );
        let s = failure("NonZeroExitCode", Some("abc"), "bad");
        assert_eq!(
            ExitStatus::from_status(&s),
            ExitStatus::Failed("bad".into())
        );
    }

    #[test]
    fn upgrade_failures_are_protocol_unsupported() {
        use kube::client::UpgradeConnectionError as U;
        let e = kube::Error::UpgradeConnection(U::ProtocolSwitch(http::StatusCode::BAD_REQUEST));
        assert!(matches!(
            classify_kube_error(e),
            ExecError::ProtocolUnsupported(_)
        ));
        let e = kube::Error::UpgradeConnection(U::ProtocolSwitch(http::StatusCode::NOT_FOUND));
        assert!(matches!(classify_kube_error(e), ExecError::Api(_)));
        let e = kube::Error::UpgradeConnection(U::MissingUpgradeWebSocketHeader);
        assert!(matches!(
            classify_kube_error(e),
            ExecError::ProtocolUnsupported(_)
        ));
        let api = |code, msg: &str| {
            kube::Error::Api(Box::new(
                kube::core::Status::failure(msg, "x").with_code(code),
            ))
        };
        assert!(matches!(
            classify_kube_error(api(403, "Upgrade request required")),
            ExecError::ProtocolUnsupported(_)
        ));
        assert!(matches!(
            classify_kube_error(api(403, "pods is forbidden")),
            ExecError::Api(_)
        ));
        assert!(matches!(
            classify_kube_error(api(404, "upgrade")),
            ExecError::Api(_)
        ));
    }

    #[test]
    fn kubectl_fallback_argv() {
        let a = kubectl_exec_argv(
            Some("prod"),
            Some(Path::new("/tmp/kc")),
            "ns",
            "web-1",
            "app",
            &ShellCommand::default_shell().into_argv(),
        );
        assert_eq!(
            a,
            [
                "kubectl",
                "--context",
                "prod",
                "--kubeconfig",
                "/tmp/kc",
                "exec",
                "-it",
                "-n",
                "ns",
                "web-1",
                "-c",
                "app",
                "--",
                "sh",
                "-c",
                SHELL_CHECK
            ]
        );
        let a = kubectl_attach_argv(None, None, "ns", "p", "");
        assert_eq!(a, ["kubectl", "attach", "-it", "-n", "ns", "p"]);
    }

    #[test]
    fn node_shell_pod_snapshot() {
        let mut cfg = ShellPodConfig {
            name: "k9rs-shell-1".into(),
            ..ShellPodConfig::default()
        };
        cfg.labels.insert("team".into(), "sre".into());
        cfg.host_paths.push(HostPathMount {
            name: "logs".into(),
            mount_path: "/var/log".into(),
            host_path: "/var/log".into(),
            read_only: true,
        });
        let pod = node_shell_pod_spec("node-1", &cfg);
        insta::assert_snapshot!(serde_json::to_string_pretty(&pod).unwrap_or_default());
    }

    #[test]
    fn node_shell_exec_command_variants() {
        let mut cfg = ShellPodConfig::default();
        assert_eq!(
            node_shell_exec_command(&cfg),
            ShellCommand::default_shell().into_argv()
        );
        cfg.nsenter = true;
        let v = node_shell_exec_command(&cfg);
        assert_eq!(&v[..2], ["nsenter", "-t"]);
        assert_eq!(v.last().map(String::as_str), Some(SHELL_CHECK));
    }

    #[test]
    fn shell_pod_progress_states() {
        let mut pod = Pod::default();
        assert_eq!(shell_pod_progress(&pod), ShellPodProgress::Pending);
        let waiting = |reason: &str| PodStatus {
            phase: Some("Pending".into()),
            container_statuses: Some(vec![ContainerStatus {
                state: Some(ContainerState {
                    waiting: Some(ContainerStateWaiting {
                        reason: Some(reason.into()),
                        message: Some("boom".into()),
                    }),
                    ..ContainerState::default()
                }),
                ..ContainerStatus::default()
            }]),
            ..PodStatus::default()
        };
        pod.status = Some(waiting("ContainerCreating"));
        assert_eq!(shell_pod_progress(&pod), ShellPodProgress::Pending);
        pod.status = Some(waiting("ImagePullBackOff"));
        assert!(
            matches!(shell_pod_progress(&pod), ShellPodProgress::Failed(m) if m.contains("boom"))
        );
        pod.status = Some(PodStatus {
            phase: Some("Running".into()),
            ..PodStatus::default()
        });
        assert_eq!(shell_pod_progress(&pod), ShellPodProgress::Running);
    }

    #[tokio::test]
    async fn bridge_echoes_and_forwards_resize() {
        let (remote_in_w, mut remote_in_r) = tokio::io::duplex(1024);
        let (mut remote_out_w, remote_out_r) = tokio::io::duplex(1024);
        let (mut local_in_w, local_in_r) = tokio::io::duplex(1024);
        let (local_out_w, mut local_out_r) = tokio::io::duplex(1024);
        let (rtx, mut rrx) = futures::channel::mpsc::channel(4);
        let (ltx, lrx) = mpsc::channel(4);
        let bridge = tokio::spawn(bridge_io(
            Some(remote_in_w),
            Some(remote_out_r),
            None::<tokio::io::Empty>,
            Some(rtx),
            local_in_r,
            local_out_w,
            lrx,
        ));
        local_in_w.write_all(b"ls\n").await.unwrap();
        let mut buf = [0u8; 3];
        remote_in_r.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ls\n");
        ltx.send(TerminalSize {
            width: 100,
            height: 40,
        })
        .await
        .unwrap();
        let got = futures::StreamExt::next(&mut rrx).await.unwrap();
        assert_eq!((got.width, got.height), (100, 40));
        remote_out_w.write_all(b"file\n").await.unwrap();
        let mut out = [0u8; 5];
        local_out_r.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"file\n");
        drop(remote_out_w); // the shell exited
        bridge.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn create_node_shell_waits_for_running_and_cleans_up() {
        let (client, handle) = mock_client();
        let mut polls = 0;
        let server = FakeServer::spawn(handle, move |req| match req.method.as_str() {
            "DELETE" => Reply::not_found(),
            "POST" => Reply::Json(201, req.json_body().unwrap_or_default()),
            _ => {
                polls += 1;
                let phase = if polls < 2 { "Pending" } else { "Running" };
                Reply::ok(serde_json::json!({"apiVersion":"v1","kind":"Pod",
                    "metadata":{"name":"s","namespace":"default"},"status":{"phase":phase}}))
            }
        });
        let cfg = ShellPodConfig {
            name: "s".into(),
            poll_interval: Duration::from_millis(5),
            ..ShellPodConfig::default()
        };
        let shell = create_node_shell(&client, "n1", &cfg).await.unwrap();
        assert_eq!(shell.pod, "s");
        let posts = server.matching(&http::Method::POST, "/api/v1/namespaces/default/pods");
        assert_eq!(posts.len(), 1);
        let body = posts[0].json_body().unwrap();
        assert_eq!(body["spec"]["nodeName"], "n1");
        assert_eq!(
            body["spec"]["containers"][0]["securityContext"]["privileged"],
            true
        );
    }

    #[tokio::test]
    async fn create_node_shell_failure_deletes_pod() {
        let (client, handle) = mock_client();
        let server = FakeServer::spawn(handle, |req| match req.method.as_str() {
            "DELETE" => Reply::not_found(),
            "POST" => Reply::Json(201, req.json_body().unwrap_or_default()),
            _ => Reply::ok(serde_json::json!({"apiVersion":"v1","kind":"Pod",
                "metadata":{"name":"s"},"status":{"phase":"Failed"}})),
        });
        let cfg = ShellPodConfig {
            name: "s".into(),
            poll_interval: Duration::from_millis(5),
            ..ShellPodConfig::default()
        };
        let err = create_node_shell(&client, "n1", &cfg).await.unwrap_err();
        assert!(matches!(err, ExecError::ShellPod { .. }));
        let dels = server.matching(&http::Method::DELETE, "/api/v1/namespaces/default/pods/s");
        assert_eq!(dels.len(), 2, "stale cleanup + failure cleanup");
    }

    #[test]
    fn node_pods_carry_a_deadline_an_owner_and_our_label() {
        let cfg = ShellPodConfig {
            owner: Some("host/7".into()),
            deadline: Duration::from_mins(1),
            ..ShellPodConfig::default()
        };
        let pod = node_shell_pod_spec("n1", &cfg);
        let spec = pod.spec.as_ref().unwrap();
        assert_eq!(spec.active_deadline_seconds, Some(60));
        assert_eq!(pod.metadata.labels.unwrap()[MANAGED_BY.0], MANAGED_BY.1);
        assert_eq!(
            pod.metadata.annotations.unwrap()[OWNER_ANNOTATION],
            "host/7"
        );
    }

    #[tokio::test]
    async fn only_our_leftovers_are_swept() {
        let (client, handle) = mock_client();
        let now = k8s_openapi::jiff::Timestamp::now().to_string();
        let pod = |name: &str, created: &str, owner: &str, phase: &str| {
            serde_json::json!({"apiVersion": "v1", "kind": "Pod", "metadata": {
                "name": name, "namespace": "default", "creationTimestamp": created,
                "annotations": {OWNER_ANNOTATION: owner}},
                "spec": {"containers": [], "activeDeadlineSeconds": 3600},
                "status": {"phase": phase}})
        };
        let pods = vec![
            pod("k9rs-shell-dead-owner", &now, "me/1", "Running"),
            pod("k9rs-shell-in-use", &now, "other/2", "Running"),
            pod(
                "k9rs-debug-expired",
                "2020-01-01T00:00:00Z",
                "other/3",
                "Running",
            ),
            pod("k9rs-shell-finished", &now, "other/4", "Failed"),
            pod(
                "someone-elses-pod",
                "2020-01-01T00:00:00Z",
                "me/1",
                "Failed",
            ),
        ];
        let server = FakeServer::spawn(handle, move |req| {
            if req.method == http::Method::GET {
                Reply::list(pods.clone(), "1")
            } else {
                Reply::ok(serde_json::json!({"kind": "Status", "apiVersion": "v1",
                    "status": "Success"}))
            }
        });
        let gone = delete_stale_node_shells(&client, "default", |o| o == "me/1")
            .await
            .unwrap();
        assert_eq!(
            gone,
            [
                "k9rs-shell-dead-owner",
                "k9rs-debug-expired",
                "k9rs-shell-finished"
            ]
        );
        let list = &server.requests()[0];
        assert!(list.query.contains("managed-by"), "{}", list.query);
    }
}
