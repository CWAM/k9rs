//! Shell, attach and node shell (k9s `s` / `a`), over `k9rs_kube::exec`.
//!
//! A session is opened on the async runtime; only then is the TUI suspended and
//! the local terminal bridged to it in raw mode. Keystrokes are read by a
//! thread that polls stdin and can be stopped, so nothing typed after the
//! session ends is swallowed. `kubectl` is used instead when `--legacy-exec` is
//! set, or when the cluster cannot do exec over WebSocket.

use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use k9rs_config::k9s::{ContextConfig, settings::ShellPod};
use k9rs_core::{Gvr, Key};
use k9rs_kube::exec::{
    ExecError, ExecSession, ExitStatus, HostPathMount, NODE_DEBUG_PREFIX, NODE_SHELL_PREFIX,
    NodeShell, ShellCommand, ShellPodConfig, attach_interactive, create_node_shell,
    delete_node_shell, delete_stale_node_shells, exec_interactive, kubectl_attach_argv,
    kubectl_exec_argv, run_pty_bridge,
};
use k9rs_tui::{DialogValue, KeyHint, PickerDialog, Selection, TypeNameDialog};
use kube::api::TerminalSize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use crate::actions::{Io, Runtime, ViewCtx, single_key, suspended};
use crate::keys::{Keys as KeyBindings, Press, Scope};
use crate::logs::DEFAULT_CONTAINER;
use crate::pf;
use crate::signals;
use crate::theme_setup;

// ----------------------------------------------------------------- settings

/// Runs `kubectl` for the legacy fallback.
pub trait Kubectl: Send + Sync {
    /// Is there a `kubectl` to run?
    fn available(&self) -> bool;

    /// Run `argv` (starting with `kubectl`) with the terminal's stdio and the
    /// extra environment `env`; returns the exit code.
    ///
    /// # Errors
    /// The process could not be started.
    fn run(&self, argv: &[String], env: &[(String, String)]) -> io::Result<Option<i32>>;
}

/// The `kubectl` on `PATH`.
pub struct SystemKubectl;

impl Kubectl for SystemKubectl {
    fn available(&self) -> bool {
        let name = format!("kubectl{}", std::env::consts::EXE_SUFFIX);
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(&name).is_file()))
    }

    fn run(&self, argv: &[String], env: &[(String, String)]) -> io::Result<Option<i32>> {
        let Some((program, rest)) = argv.split_first() else {
            return Err(io::Error::other("empty command"));
        };
        let status = Command::new(program)
            .args(rest)
            .envs(env.iter().cloned())
            .status()?;
        Ok(status.code())
    }
}

/// Everything shell and port-forward flows are configured with.
#[derive(Clone)]
pub struct ExecSettings {
    /// `--legacy-exec`: always use `kubectl`.
    pub legacy_exec: bool,
    /// How `kubectl` is run.
    pub kubectl: Arc<dyn Kubectl>,
    /// `k9s.shellPod`: the node shell pod.
    pub shell_pod: Option<ShellPod>,
    /// `k9s.portForwardAddress`.
    pub port_forward_address: String,
    /// `k9rs.restore_port_forwards`: start saved forwards on connect.
    pub restore_port_forwards: bool,
    /// The `state.yaml` forwards are remembered in; `None` disables.
    pub forwards_path: Option<PathBuf>,
    /// `k9rs.debug.image`; empty for the default.
    pub debug_image: String,
    /// `k9rs.node_shell.deadline_secs`; `None` for the default.
    pub node_shell_deadline: Option<std::time::Duration>,
    /// The `kubectl` fallback was announced already.
    pub announced: Arc<AtomicBool>,
}

impl Default for ExecSettings {
    fn default() -> Self {
        Self {
            legacy_exec: false,
            kubectl: Arc::new(SystemKubectl),
            shell_pod: None,
            port_forward_address: "localhost".into(),
            restore_port_forwards: false,
            forwards_path: None,
            debug_image: String::new(),
            node_shell_deadline: None,
            announced: Arc::default(),
        }
    }
}

/// The shell and port-forward side of a [`ViewCtx`].
#[derive(Clone, Default)]
pub struct ExecEnv {
    /// Settings.
    pub settings: Arc<ExecSettings>,
    /// Config directory, for per-context settings.
    pub config_dir: Option<PathBuf>,
    /// The session's port-forwards.
    pub forwards: Option<pf::Forwards>,
}

impl ExecEnv {
    /// The per-context config of `cluster`/`context`, if there is one.
    pub fn context_config(&self, cluster: &str, context: &str) -> Option<ContextConfig> {
        theme_setup::context_config(self.config_dir.as_deref()?, cluster, context)
    }
}

// --------------------------------------------------------------------- keys

fn context_of(ctx: &ViewCtx) -> (&str, &str) {
    (
        ctx.cluster.cluster.as_deref().unwrap_or_default(),
        ctx.cluster.context.as_deref().unwrap_or_default(),
    )
}

fn node_shell_enabled(ctx: &ViewCtx) -> bool {
    let (cluster, context) = context_of(ctx);
    ctx.exec
        .context_config(cluster, context)
        .is_some_and(|c| c.feature_gates.node_shell)
}

fn is(key: Key, spec: &str) -> bool {
    single_key(spec) == Some(k9rs_tui::keymap::normalize(key))
}

/// Keys the action table cannot answer: `s` and `shift-d` on nodes. Returns
/// `true` when the key was taken.
pub async fn on_key(ctx: &ViewCtx, rt: &Runtime, io: &Io, press: &Press, sel: &Selection) -> bool {
    let key = press.key;
    let Some(row) = &sel.key else { return false };
    if ctx.plain && ctx.gvr == Gvr::nodes() && is(key, "s") && press.allows("shell") {
        node_shell(ctx, rt, io, &row.name).await;
        return true;
    }
    if ctx.plain && ctx.gvr == Gvr::nodes() && is(key, "shift-d") && press.allows("node.debug") {
        node_debug(ctx, rt, io, &row.name).await;
        return true;
    }
    false
}

/// Footer hints the action table does not produce.
pub fn extra_hints(ctx: &ViewCtx, keys: &KeyBindings) -> Vec<KeyHint> {
    if ctx.plain && ctx.gvr == Gvr::nodes() && !ctx.read_only && node_shell_enabled(ctx) {
        return [("shell", "node shell"), ("node.debug", "node debug")]
            .into_iter()
            .filter_map(|(id, what)| Some(KeyHint::new(keys.first(Scope::Table, id)?, what)))
            .collect();
    }
    Vec::new()
}

// -------------------------------------------------------------------- flows

/// Shell into a container, or attach to its main process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `s`
    Shell,
    /// `a`
    Attach,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Attach => "attach",
        }
    }

    fn subresource(self) -> &'static str {
        match self {
            Self::Shell => "pods/exec",
            Self::Attach => "pods/attach",
        }
    }
}

/// Container names of a pod that can be exec'ed into.
pub fn container_names(pod: &Value) -> Vec<String> {
    ["/spec/containers", "/spec/ephemeralContainers"]
        .iter()
        .filter_map(|p| pod.pointer(p).and_then(Value::as_array))
        .flatten()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

fn container_has_tty(pod: &Value, name: &str) -> bool {
    pod.pointer("/spec/containers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(name))
        .is_some_and(|c| c.get("tty").and_then(Value::as_bool) == Some(true))
}

fn is_windows(pod: &Value) -> bool {
    ["/spec/os/name", "/spec/nodeSelector/kubernetes.io~1os"]
        .iter()
        .any(|p| pod.pointer(p).and_then(Value::as_str) == Some("windows"))
}

async fn pick_container(io: &Io, mode: Mode, pod: &Value, label: &str) -> Option<String> {
    let mut names = container_names(pod);
    if mode == Mode::Shell
        && let Some(d) = pod
            .pointer("/metadata/annotations")
            .and_then(|a| a.get(DEFAULT_CONTAINER))
            .and_then(Value::as_str)
        && names.iter().any(|n| n == d)
    {
        return Some(d.to_owned());
    }
    match names.len() {
        0 => {
            io.error(format!("{label} has no containers"));
            None
        }
        1 => names.pop(),
        _ => {
            let picker = PickerDialog::new(format!("{} {label}", mode.label()), names.clone());
            match io.ask(picker).await? {
                DialogValue::Picked(i) => names.get(i).cloned(),
                _ => None,
            }
        }
    }
}

/// `true` if the user may `create` `subresource` in `ns`; says so otherwise.
pub(crate) async fn allowed(ctx: &ViewCtx, io: &Io, subresource: &str, ns: &str) -> bool {
    let gvr = Gvr::pods().with_resource(subresource);
    let ok = ctx.access.can_i("create", &gvr, Some(ns)).await;
    if !ok {
        io.error(format!(
            "not allowed: you cannot create {subresource} in namespace {ns}"
        ));
    }
    ok
}

/// What to run, however it is reached.
struct Request {
    mode: Mode,
    ns: String,
    pod: String,
    container: String,
    command: Vec<String>,
    tty: bool,
}

/// The pod to open a session in. `None`, with the reason shown, when `what` is
/// disabled by read-only mode, or the pod is missing or not running.
pub(crate) async fn running_pod(
    ctx: &ViewCtx,
    io: &Io,
    ns: &str,
    pod: &str,
    what: &str,
) -> Option<Value> {
    if !io.writable(ctx.read_only, what) {
        return None;
    }
    let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
        kube::Api::namespaced(ctx.client.clone(), ns);
    let object = match api.get(pod).await {
        Ok(p) => serde_json::to_value(p).unwrap_or_default(),
        Err(e) => {
            io.error(format!("{ns}/{pod}: {e}"));
            return None;
        }
    };
    let phase = object.pointer("/status/phase").and_then(Value::as_str);
    if phase != Some("Running") {
        io.error(format!(
            "{ns}/{pod} is not running (phase {})",
            phase.unwrap_or("unknown")
        ));
        return None;
    }
    Some(object)
}

/// `s` / `a` on a pod or container.
pub async fn open(
    ctx: &ViewCtx,
    rt: &Runtime,
    io: &Io,
    mode: Mode,
    ns: &str,
    pod: &str,
    container: Option<String>,
) {
    let label = format!("{ns}/{pod}");
    let Some(object) = running_pod(ctx, io, ns, pod, mode.label()).await else {
        return;
    };
    if !allowed(ctx, io, mode.subresource(), ns).await {
        return;
    }
    let container = match container {
        Some(c) => c,
        None => match pick_container(io, mode, &object, &label).await {
            Some(c) => c,
            None => return,
        },
    };
    if !io.writable(ctx.read_only, mode.label()) {
        return;
    }
    // Whatever is typed while connecting is not for the table.
    io.hold_keys();
    let command = match mode {
        Mode::Shell if is_windows(&object) => ShellCommand::windows().into_argv(),
        Mode::Shell => ShellCommand::default_shell().into_argv(),
        Mode::Attach => Vec::new(),
    };
    let tty = mode == Mode::Shell || container_has_tty(&object, &container);
    let req = Request {
        mode,
        ns: ns.to_owned(),
        pod: pod.to_owned(),
        container,
        command,
        tty,
    };
    run(ctx, rt, io, req).await;
}

/// Attach to a container with a TTY that was just started (a debug container).
/// The caller has checked read-only mode and `pods/attach`.
pub async fn attach_container(
    ctx: &ViewCtx,
    rt: &Runtime,
    io: &Io,
    ns: &str,
    pod: &str,
    container: String,
) {
    let req = Request {
        mode: Mode::Attach,
        ns: ns.to_owned(),
        pod: pod.to_owned(),
        container,
        command: Vec::new(),
        tty: true,
    };
    run(ctx, rt, io, req).await;
}

/// Run a request natively, falling back to `kubectl`, and flash how it ended.
async fn run(ctx: &ViewCtx, rt: &Runtime, io: &Io, req: Request) {
    let what = format!(
        "{} {}/{}:{}",
        req.mode.label(),
        req.ns,
        req.pod,
        req.container
    );
    let settings = &ctx.exec.settings;
    if io.stale() {
        return;
    }
    if settings.legacy_exec {
        return legacy(ctx, rt, io, &req, &what).await;
    }
    let session = match req.mode {
        Mode::Shell => {
            exec_interactive(
                &ctx.client,
                &req.ns,
                &req.pod,
                &req.container,
                req.command.clone(),
                req.tty,
            )
            .await
        }
        Mode::Attach => {
            attach_interactive(&ctx.client, &req.ns, &req.pod, &req.container, req.tty).await
        }
    };
    let session = match session {
        Ok(s) => s,
        Err(ExecError::ProtocolUnsupported(why)) if settings.kubectl.available() => {
            if !settings.announced.swap(true, Ordering::SeqCst) {
                io.status(format!("no exec over WebSocket ({why}); using kubectl"));
            }
            return legacy(ctx, rt, io, &req, &what).await;
        }
        Err(e) => return io.error(format!("{what}: {e}")),
    };
    // The context may have been switched while connecting.
    if io.stale() {
        return;
    }
    let banner = format!(
        "<<k9rs-{}>> Pod: {}/{} | Container: {}{}\r\n",
        req.mode.label(),
        req.ns,
        req.pod,
        req.container,
        if req.mode == Mode::Attach {
            " | detach: ctrl-p ctrl-q"
        } else {
            ""
        }
    );
    let keys = Keys {
        detach_chord: req.mode == Mode::Attach,
        detach_ctrl_c: req.mode == Mode::Attach && !req.tty,
    };
    let tty = req.tty;
    let handle = tokio::runtime::Handle::current();
    let ended = suspended(rt.suspend.as_ref(), move || {
        handle.block_on(interact(session, &banner, tty, keys))
    })
    .await;
    io.idle();
    match ended {
        Some(Ok(End::Exited(ExitStatus::Success))) => io.status(format!("{what} exited")),
        Some(Ok(End::Exited(ExitStatus::Code(c)))) => {
            io.status(format!("{what} exited with status {c}"));
        }
        Some(Ok(End::Exited(ExitStatus::Failed(m)))) => io.error(format!("{what}: {m}")),
        Some(Ok(End::Detached)) => io.status(format!("{what} detached")),
        Some(Err(e)) => io.error(format!("{what}: {e}")),
        None => io.error("the terminal could not be suspended"),
    }
}

async fn legacy(ctx: &ViewCtx, rt: &Runtime, io: &Io, req: &Request, what: &str) {
    let kubectl = ctx.exec.settings.kubectl.clone();
    if !kubectl.available() {
        return io.error(format!("{what}: kubectl is not on PATH"));
    }
    let context = ctx.cluster.context.as_deref();
    // Several files can only be handed over through the environment.
    let paths = ctx.cluster.kubeconfig.as_deref().unwrap_or_default();
    let several = std::env::split_paths(paths).count() > 1;
    let file = (!paths.is_empty() && !several).then(|| PathBuf::from(paths));
    let env: Vec<(String, String)> = if several {
        vec![("KUBECONFIG".into(), paths.to_owned())]
    } else {
        Vec::new()
    };
    let argv = match req.mode {
        Mode::Shell => kubectl_exec_argv(
            context,
            file.as_deref(),
            &req.ns,
            &req.pod,
            &req.container,
            &req.command,
        ),
        Mode::Attach => {
            kubectl_attach_argv(context, file.as_deref(), &req.ns, &req.pod, &req.container)
        }
    };
    let res = suspended(rt.suspend.as_ref(), move || kubectl.run(&argv, &env)).await;
    io.idle();
    match res {
        Some(Ok(Some(0))) => io.status(format!("{what} exited")),
        Some(Ok(code)) => io.status(format!(
            "{what} exited with {}",
            code.map_or_else(|| "a signal".to_owned(), |c| format!("status {c}"))
        )),
        Some(Err(e)) => io.error(format!("{what}: kubectl: {e}")),
        None => io.error("the terminal could not be suspended"),
    }
}

// --------------------------------------------------------------- node shell

/// The node shell pod settings of `k9s.shellPod`.
pub fn shell_pod_config(c: Option<&ShellPod>) -> ShellPodConfig {
    let mut out = ShellPodConfig::default();
    let Some(c) = c else { return out };
    if !c.image.is_empty() {
        out.image.clone_from(&c.image);
    }
    if !c.namespace.is_empty() {
        out.namespace.clone_from(&c.namespace);
    }
    if !c.limits.is_empty() {
        out.limits.clone_from(&c.limits);
    }
    out.command.clone_from(&c.command);
    out.args.clone_from(&c.args);
    out.labels.clone_from(&c.labels);
    out.image_pull_secrets = c
        .image_pull_secrets
        .iter()
        .map(|s| s.name.clone())
        .collect();
    out.image_pull_policy = Some(c.image_pull_policy.clone()).filter(|p| !p.is_empty());
    out.tty = c.tty;
    out.host_paths = c
        .host_path_volume
        .iter()
        .map(|h| HostPathMount {
            name: h.name.clone(),
            mount_path: h.mount_path.clone(),
            host_path: h.host_path.clone(),
            read_only: h.read_only,
        })
        .collect();
    out
}

/// Which helper pod to run on a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodePod {
    /// `s`: a privileged shell (`k9s.shellPod`).
    Shell,
    /// `shift-d`: `kubectl debug node/…`.
    Debug,
}

impl NodePod {
    fn label(self) -> &'static str {
        match self {
            Self::Shell => "node shell",
            Self::Debug => "node debug",
        }
    }
}

async fn node_shell(ctx: &ViewCtx, rt: &Runtime, io: &Io, node: &str) {
    node_session(ctx, rt, io, node, NodePod::Shell).await;
}

async fn node_debug(ctx: &ViewCtx, rt: &Runtime, io: &Io, node: &str) {
    node_session(ctx, rt, io, node, NodePod::Debug).await;
}

/// This machine's name, to tell our own pods from those of others.
fn host_name() -> String {
    #[cfg(unix)]
    {
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(not(unix))]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
}

/// What tells this machine from another with the same host name; empty where
/// the system keeps no such id (macOS, Windows).
fn machine_id() -> String {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .map(|id| id.trim().to_owned())
        .unwrap_or_default()
}

/// The owner annotation of this process: `host/machine/pid`.
fn owner_id() -> String {
    format!("{}/{}/{}", host_name(), machine_id(), std::process::id())
}

/// Was the pod's `owner` ([`owner_id`]) a process of this machine that has
/// ended (or this one, which holds no node pod when it asks)?
fn owner_gone(owner: &str) -> bool {
    let mut parts = owner.rsplitn(3, '/');
    let (Some(pid), Some(machine), Some(host)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let Ok(pid) = pid.parse::<u32>() else {
        return false;
    };
    host == host_name()
        && machine == machine_id()
        && (pid == std::process::id() || !process_runs(pid))
}

#[cfg(unix)]
fn process_runs(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    // Any error other than "no such process" means it exists.
    rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH)
}

/// Unknown here: such pods wait for their deadline.
#[cfg(not(unix))]
fn process_runs(_pid: u32) -> bool {
    true
}

/// The pod of a node session, for this process on this machine.
fn node_pod_config(ctx: &ViewCtx, kind: NodePod) -> ShellPodConfig {
    let mut cfg = shell_pod_config(ctx.exec.settings.shell_pod.as_ref());
    cfg.owner = Some(owner_id());
    if let Some(deadline) = ctx.exec.settings.node_shell_deadline {
        cfg.deadline = deadline;
    }
    // Random: a pod of this name is deleted before it is created, and process
    // ids and host names repeat between machines.
    let suffix = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0_u8) & 0xff_ffff;
    let prefix = match kind {
        NodePod::Shell => NODE_SHELL_PREFIX,
        NodePod::Debug => NODE_DEBUG_PREFIX,
    };
    cfg.name = format!("{prefix}{}-{suffix:06x}", std::process::id());
    if kind == NodePod::Debug {
        // As `kubectl debug node/…`: the image's own command, not privileged.
        cfg.image = crate::debug::image_or_default(&ctx.exec.settings.debug_image);
        cfg.command.clear();
        cfg.args.clear();
        cfg.limits.clear();
        cfg.host_paths.clear();
        cfg.privileged = false;
        cfg.host_ipc = true;
        cfg.host_writable = true;
        cfg.tty = true;
    }
    cfg
}

async fn node_session(ctx: &ViewCtx, rt: &Runtime, io: &Io, node: &str, kind: NodePod) {
    let what = kind.label();
    if !io.writable(ctx.read_only, what) {
        return;
    }
    if !node_shell_enabled(ctx) {
        return io.error(format!(
            "{what} is disabled (set featureGates.nodeShell for this context)"
        ));
    }
    let cfg = node_pod_config(ctx, kind);
    let ns = cfg.namespace.clone();
    let connect = match kind {
        NodePod::Shell => "pods/exec",
        NodePod::Debug => "pods/attach",
    };
    if !allowed(ctx, io, "pods", &ns).await || !allowed(ctx, io, connect, &ns).await {
        return;
    }
    let lines = match kind {
        NodePod::Shell => vec![
            format!("Run a privileged pod on node {node} (namespace {ns})."),
            "It has the node's PID and network namespaces and its filesystem.".to_owned(),
        ],
        NodePod::Debug => vec![
            format!(
                "Run a pod of {} on node {node} (namespace {ns}).",
                cfg.image
            ),
            "It has the node's PID, network and IPC namespaces, and its".to_owned(),
            "filesystem (writable) at /host. It is deleted afterwards.".to_owned(),
        ],
    };
    let title = match kind {
        NodePod::Shell => "Node shell",
        NodePod::Debug => "Node debug",
    };
    let confirm = TypeNameDialog::new(title, lines, node.to_owned());
    if io.ask(confirm).await.is_none() || !io.writable(ctx.read_only, what) {
        return;
    }
    // Esc cancels: the pod is then deleted again without opening the shell.
    io.hold_keys();
    // Pods of earlier runs that never got to delete them. Listing may be
    // forbidden; the deadline still ends them.
    match delete_stale_node_shells(&ctx.client, &ns, owner_gone).await {
        Ok(old) if !old.is_empty() => {
            io.status(format!("removed leftover pod(s): {}", old.join(", ")));
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "cannot look for leftover node pods"),
    }
    // Registered before it exists: a signal may arrive while it starts.
    let expected = NodeShell {
        namespace: ns.clone(),
        pod: cfg.name.clone(),
        container: String::new(),
        command: Vec::new(),
    };
    let _on_exit = signals::delete_on_exit(ctx.client.clone(), expected);
    let shell = match create_with_progress(ctx, io, node, what, &cfg).await {
        Ok(s) => s,
        Err(e) => return io.error(format!("{what} on {node}: {e}")),
    };
    if !io.stale() {
        match kind {
            NodePod::Shell => {
                let req = Request {
                    mode: Mode::Shell,
                    ns: shell.namespace.clone(),
                    pod: shell.pod.clone(),
                    container: shell.container.clone(),
                    command: shell.command.clone(),
                    tty: true,
                };
                run(ctx, rt, io, req).await;
            }
            NodePod::Debug => {
                let container = shell.container.clone();
                attach_container(ctx, rt, io, &shell.namespace, &shell.pod, container).await;
            }
        }
    }
    // Whatever happened above, the pod goes away.
    if let Err(e) = delete_node_shell(&ctx.client, &shell).await {
        io.error(format!(
            "could not delete {what} pod {}/{}: {e}",
            shell.namespace, shell.pod
        ));
    }
}

async fn create_with_progress(
    ctx: &ViewCtx,
    io: &Io,
    node: &str,
    what: &str,
    cfg: &ShellPodConfig,
) -> Result<NodeShell, ExecError> {
    let create = create_node_shell(&ctx.client, node, cfg);
    tokio::pin!(create);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut secs = 0;
    loop {
        tokio::select! {
            res = &mut create => return res,
            _ = tick.tick() => {
                io.status(format!("launching {what} on {node}… {secs}s"));
                secs += 1;
            }
        }
    }
}

// ----------------------------------------------------------------- terminal

#[derive(Debug, Clone, Copy)]
struct Keys {
    /// ctrl-p ctrl-q ends the session locally.
    detach_chord: bool,
    /// So does ctrl-c (attach without a TTY: nothing else would end it).
    detach_ctrl_c: bool,
}

/// Watches the typed bytes for a detach request.
#[derive(Debug)]
struct Detach {
    keys: Keys,
    ctrl_p: bool,
}

impl Detach {
    fn new(keys: Keys) -> Self {
        Self {
            keys,
            ctrl_p: false,
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> bool {
        for &b in bytes {
            if (self.keys.detach_ctrl_c && b == 0x03)
                || (self.keys.detach_chord && self.ctrl_p && b == 0x11)
            {
                return true;
            }
            self.ctrl_p = b == 0x10;
        }
        false
    }
}

enum End {
    Exited(ExitStatus),
    Detached,
}

/// Reads stdin and the terminal size until stopped (or dropped).
struct Input {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Input {
    fn start(
        keys: mpsc::Sender<Vec<u8>>,
        sizes: mpsc::Sender<TerminalSize>,
        detach: oneshot::Sender<()>,
        mut watch: Detach,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut detach = Some(detach);
            let mut last = (0, 0);
            let mut buf = [0u8; 4096];
            while !stopped.load(Ordering::SeqCst) {
                if let Ok(size) = crossterm::terminal::size()
                    && size != last
                {
                    last = size;
                    let _ = sizes.try_send(TerminalSize {
                        width: size.0,
                        height: size.1,
                    });
                }
                match read_stdin(&mut buf) {
                    Ok(None) => {}
                    Ok(Some(0)) | Err(_) => break,
                    Ok(Some(n)) => {
                        if watch.feed(&buf[..n])
                            && let Some(d) = detach.take()
                        {
                            let _ = d.send(());
                            break;
                        }
                        if keys.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Reads are polled, so the thread notices quickly.
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Wait up to 50 ms for input; `None` when there was none.
#[cfg(unix)]
fn read_stdin(buf: &mut [u8]) -> io::Result<Option<usize>> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let stdin = rustix::stdio::stdin();
    let wait = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
    match poll(&mut fds, Some(&wait)) {
        Ok(0) | Err(rustix::io::Errno::INTR) => Ok(None),
        Ok(_) => Ok(Some(rustix::io::read(stdin, buf)?)),
        Err(e) => Err(e.into()),
    }
}

/// The Windows console has no readiness to poll on stdin that would be safe to
/// use, and a blocked read cannot be interrupted: read key events instead, and
/// send what a VT terminal would have sent.
#[cfg(not(unix))]
fn read_stdin(buf: &mut [u8]) -> io::Result<Option<usize>> {
    read_console(buf)
}

/// Wait up to 50 ms for a key; `None` when there was none.
#[cfg(any(not(unix), test))]
fn read_console(buf: &mut [u8]) -> io::Result<Option<usize>> {
    use crossterm::event::{Event, poll, read};
    if !poll(Duration::from_millis(50))? {
        return Ok(None);
    }
    let bytes = match read()? {
        Event::Key(k) => key_bytes(&k),
        Event::Paste(text) => text.into_bytes(),
        _ => Vec::new(),
    };
    // Pastes arrive as keys on Windows, so this does not cut anything short.
    let n = bytes.len().min(buf.len());
    buf[..n].copy_from_slice(&bytes[..n]);
    Ok((n > 0).then_some(n))
}

/// The bytes a VT terminal sends for a key press.
#[cfg(any(not(unix), test))]
fn key_bytes(key: &crossterm::event::KeyEvent) -> Vec<u8> {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
    if key.kind == KeyEventKind::Release {
        return Vec::new();
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let fixed: &[u8] = match key.code {
        KeyCode::Char(c) => {
            let mut out = Vec::new();
            let control = match c {
                'a'..='z' | 'A'..='Z' | '[' | '\\' | ']' => Some((c as u8) & 0x1f),
                ' ' => Some(0),
                _ => None,
            };
            match control {
                Some(b) if ctrl => {
                    if alt {
                        out.push(0x1b);
                    }
                    out.push(b);
                }
                _ => {
                    // AltGr is reported as ctrl+alt with the character typed.
                    if alt && !ctrl {
                        out.push(0x1b);
                    }
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
            }
            return out;
        }
        KeyCode::Enter => b"\r",
        KeyCode::Backspace => b"\x7f",
        KeyCode::Tab => b"\t",
        KeyCode::BackTab => b"\x1b[Z",
        KeyCode::Esc => b"\x1b",
        KeyCode::Up => b"\x1b[A",
        KeyCode::Down => b"\x1b[B",
        KeyCode::Right => b"\x1b[C",
        KeyCode::Left => b"\x1b[D",
        KeyCode::Home => b"\x1b[H",
        KeyCode::End => b"\x1b[F",
        KeyCode::Insert => b"\x1b[2~",
        KeyCode::Delete => b"\x1b[3~",
        KeyCode::PageUp => b"\x1b[5~",
        KeyCode::PageDown => b"\x1b[6~",
        KeyCode::F(1) => b"\x1bOP",
        KeyCode::F(2) => b"\x1bOQ",
        KeyCode::F(3) => b"\x1bOR",
        KeyCode::F(4) => b"\x1bOS",
        KeyCode::F(5) => b"\x1b[15~",
        KeyCode::F(6) => b"\x1b[17~",
        KeyCode::F(7) => b"\x1b[18~",
        KeyCode::F(8) => b"\x1b[19~",
        KeyCode::F(9) => b"\x1b[20~",
        KeyCode::F(10) => b"\x1b[21~",
        KeyCode::F(11) => b"\x1b[23~",
        KeyCode::F(12) => b"\x1b[24~",
        _ => b"",
    };
    fixed.to_vec()
}

/// Sequences undoing modes a remote program may have left on.
const RESET: &[u8] = b"\x1b[?1049l\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\
\x1b[?2004l\x1b[r\x1b[0m";

/// Without a TTY the remote sends bare `\n`; the raw local terminal needs `\r\n`.
fn crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

async fn print(mut from: impl tokio::io::AsyncRead + Unpin, raw_newlines: bool) {
    let mut out = tokio::io::stdout();
    let mut buf = vec![0u8; 16 * 1024];
    while let Ok(n) = from.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let chunk = if raw_newlines {
            buf[..n].to_vec()
        } else {
            crlf(&buf[..n])
        };
        if out.write_all(&chunk).await.is_err() || out.flush().await.is_err() {
            break;
        }
    }
}

/// Own the terminal for one session. The TUI must be suspended.
async fn interact(
    mut session: ExecSession,
    banner: &str,
    tty: bool,
    keys: Keys,
) -> io::Result<End> {
    crossterm::terminal::enable_raw_mode()?;
    let mut out = tokio::io::stdout();
    out.write_all(format!("\x1b[2J\x1b[H{banner}").as_bytes())
        .await?;
    out.flush().await?;

    let (key_tx, mut key_rx) = mpsc::channel::<Vec<u8>>(64);
    let (size_tx, size_rx) = mpsc::channel(8);
    let (detach_tx, detach_rx) = oneshot::channel();
    let input = Input::start(key_tx, size_tx, detach_tx, Detach::new(keys));
    let (mut stdin_w, stdin_r) = tokio::io::duplex(8 * 1024);
    let feed = tokio::spawn(async move {
        while let Some(bytes) = key_rx.recv().await {
            if stdin_w.write_all(&bytes).await.is_err() {
                break;
            }
        }
        // End of input must not close the remote stdin.
        std::future::pending::<()>().await;
    });
    let errors = session.take_stderr().map(|e| tokio::spawn(print(e, false)));
    let (stdout_w, stdout_r) = tokio::io::duplex(64 * 1024);
    let screen = tokio::spawn(print(stdout_r, tty));

    let detached = tokio::select! {
        res = run_pty_bridge(&mut session, stdin_r, stdout_w, size_rx) => res.map(|()| false),
        Ok(()) = detach_rx => Ok(true),
    };
    feed.abort();
    let _ = feed.await;
    drop(input);
    let _ = screen.await;
    let end = match detached {
        Ok(true) => Ok(End::Detached),
        Ok(false) => Ok(End::Exited(
            tokio::time::timeout(Duration::from_secs(5), session.join())
                .await
                .unwrap_or_else(|_| ExitStatus::Failed("no exit status from the server".into())),
        )),
        Err(e) => Err(e),
    };
    if let Some(e) = errors {
        e.abort();
    }
    out.write_all(RESET).await?;
    out.flush().await?;
    crossterm::terminal::disable_raw_mode()?;
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detach_needs_the_whole_chord() {
        let keys = Keys {
            detach_chord: true,
            detach_ctrl_c: false,
        };
        let mut d = Detach::new(keys);
        assert!(!d.feed(b"\x10a\x11\x03"));
        assert!(!d.feed(b"\x10"));
        assert!(d.feed(b"\x11"), "chord split over two reads");
        let mut d = Detach::new(Keys {
            detach_chord: false,
            detach_ctrl_c: true,
        });
        assert!(!d.feed(b"\x10\x11"));
        assert!(d.feed(b"\x03"));
    }

    #[test]
    fn containers_and_tty_come_from_the_pod_spec() {
        let pod = json!({"spec": {
            "containers": [{"name": "a", "tty": true}, {"name": "b"}],
            "ephemeralContainers": [{"name": "dbg"}],
            "nodeSelector": {"kubernetes.io/os": "windows"},
        }});
        assert_eq!(container_names(&pod), ["a", "b", "dbg"]);
        assert!(container_has_tty(&pod, "a") && !container_has_tty(&pod, "b"));
        assert!(is_windows(&pod) && !is_windows(&json!({})));
    }

    #[test]
    fn shell_pod_settings_override_defaults_only_when_set() {
        assert_eq!(
            shell_pod_config(Some(&ShellPod::default())).image,
            ShellPodConfig::default().image
        );
        let c = ShellPod {
            image: "alpine:3".into(),
            namespace: "ops".into(),
            command: vec!["ash".into()],
            ..ShellPod::default()
        };
        let got = shell_pod_config(Some(&c));
        assert_eq!(
            (got.image.as_str(), got.namespace.as_str()),
            ("alpine:3", "ops")
        );
        assert_eq!(got.command, ["ash"]);
    }

    #[test]
    fn node_shell_is_off_without_a_context_config() {
        assert!(ExecEnv::default().context_config("c", "x").is_none());
        let dir = tempfile::tempdir().unwrap();
        let env = ExecEnv {
            config_dir: Some(dir.path().to_owned()),
            ..ExecEnv::default()
        };
        assert!(env.context_config("c", "x").is_none());
        let path = k9rs_config::paths::context_config_path(dir.path(), "c", "x");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "k9s:\n  featureGates:\n    nodeShell: true\n").unwrap();
        assert!(
            env.context_config("c", "x")
                .unwrap()
                .feature_gates
                .node_shell
        );
    }

    #[test]
    fn console_keys_become_terminal_bytes() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        let key = |code, mods| key_bytes(&KeyEvent::new(code, mods));
        let none = KeyModifiers::NONE;
        assert_eq!(key(KeyCode::Char('é'), none), "é".as_bytes());
        assert_eq!(key(KeyCode::Char('c'), KeyModifiers::CONTROL), [3]);
        assert_eq!(key(KeyCode::Char('b'), KeyModifiers::ALT), b"\x1bb");
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(key(KeyCode::Char('@'), altgr), b"@");
        assert_eq!(key(KeyCode::Enter, none), b"\r");
        assert_eq!(key(KeyCode::Up, none), b"\x1b[A");
        let release = KeyEvent::new_with_kind(KeyCode::Char('x'), none, KeyEventKind::Release);
        assert!(key_bytes(&release).is_empty(), "{:?}", key_bytes(&release));
        // Only here so the Windows reader is type-checked everywhere.
        let _: fn(&mut [u8]) -> io::Result<Option<usize>> = read_console;
    }

    #[test]
    fn only_dead_processes_of_this_machine_have_left_pods() {
        let me = format!("{}/{}", host_name(), machine_id());
        assert!(owner_gone(&owner_id()));
        assert!(!owner_gone(&format!("elsewhere-{me}/1")));
        // SEC-8: the same host name is not the same machine.
        let namesake = format!("{}/another-machine/{}", host_name(), i32::MAX);
        assert!(!owner_gone(&namesake));
        assert!(!owner_gone("nonsense"));
        #[cfg(unix)]
        {
            assert!(!owner_gone(&format!("{me}/1")));
            assert!(owner_gone(&format!("{me}/{}", i32::MAX)));
        }
    }
}
