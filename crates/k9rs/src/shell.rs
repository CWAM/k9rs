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

use k9rs_config::k9s::{ContextConfig, ContextConfigFile, settings::ShellPod};
use k9rs_core::{Gvr, Key};
use k9rs_kube::exec::{
    ExecError, ExecSession, ExitStatus, HostPathMount, NodeShell, ShellCommand, ShellPodConfig,
    attach_interactive, create_node_shell, delete_node_shell, exec_interactive,
    kubectl_attach_argv, kubectl_exec_argv, run_pty_bridge,
};
use k9rs_tui::{DialogValue, KeyHint, PickerDialog, Selection, TypeNameDialog};
use kube::api::TerminalSize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use crate::actions::{Io, Runtime, ViewCtx, single_key, suspended};
use crate::msg::UiCmd;
use crate::pf;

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
    /// Config directory, for per-context settings.
    pub config_dir: Option<PathBuf>,
    /// `k9s.portForwardAddress`.
    pub port_forward_address: String,
    /// `k9rs.restore_port_forwards`: start saved forwards on connect.
    pub restore_port_forwards: bool,
    /// Where forwards are remembered; `None` disables.
    pub forwards_path: Option<PathBuf>,
    /// The `kubectl` fallback was announced already.
    pub announced: Arc<AtomicBool>,
}

impl Default for ExecSettings {
    fn default() -> Self {
        Self {
            legacy_exec: false,
            kubectl: Arc::new(SystemKubectl),
            shell_pod: None,
            config_dir: None,
            port_forward_address: "localhost".into(),
            restore_port_forwards: false,
            forwards_path: None,
            announced: Arc::default(),
        }
    }
}

impl ExecSettings {
    /// The per-context config of `cluster`/`context`, if there is one.
    pub fn context_config(&self, cluster: &str, context: &str) -> Option<ContextConfig> {
        let dir = self.config_dir.as_deref()?;
        let imported = k9rs_config::import::context_config_path(dir, cluster, context);
        // k9s's own layout, which per-context skins are read from.
        let k9s = dir
            .join("clusters")
            .join(cluster)
            .join(context)
            .join("config.yaml");
        [imported, k9s]
            .iter()
            .find(|p| p.is_file())
            .and_then(|p| k9rs_config::parse::load_file::<ContextConfigFile>(p).ok())
            .map(|f| f.value.k9s)
    }
}

/// The shell and port-forward side of a [`ViewCtx`].
#[derive(Clone, Default)]
pub struct ExecEnv {
    /// Settings.
    pub settings: Arc<ExecSettings>,
    /// Container views: `(namespace, pod)` whose containers are listed.
    pub containers_of: Option<(String, String)>,
    /// The session's port-forwards.
    pub forwards: Option<pf::Forwards>,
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
        .settings
        .context_config(cluster, context)
        .is_some_and(|c| c.feature_gates.node_shell)
}

fn is(key: Key, spec: &str) -> bool {
    single_key(spec) == Some(k9rs_tui::keymap::normalize(key))
}

/// Keys the action table cannot answer: those of the container view, and `s`
/// on nodes. Returns `true` when the key was taken.
pub async fn on_key(ctx: &ViewCtx, rt: &Runtime, io: &Io, key: Key, sel: &Selection) -> bool {
    let Some(row) = &sel.key else { return false };
    if let Some((ns, pod)) = &ctx.exec.containers_of {
        let container = Some(row.name.clone());
        if is(key, "s") {
            open(ctx, rt, io, Mode::Shell, ns, pod, container).await;
        } else if is(key, "a") {
            open(ctx, rt, io, Mode::Attach, ns, pod, container).await;
        } else if is(key, "shift-f") {
            pf::forward_dialog(ctx, io, ns, pod, container.as_deref()).await;
        } else {
            return false;
        }
        return true;
    }
    if ctx.plain && ctx.gvr == Gvr::nodes() && is(key, "s") {
        node_shell(ctx, rt, io, &row.name).await;
        return true;
    }
    false
}

/// Footer hints the action table does not produce.
pub fn extra_hints(ctx: &ViewCtx) -> Vec<KeyHint> {
    if ctx.exec.containers_of.is_some() {
        let mut hints = vec![KeyHint::new("shift-f", "port-forward")];
        if !ctx.read_only {
            hints.push(KeyHint::new("s", "shell"));
            hints.push(KeyHint::new("a", "attach"));
        }
        return hints;
    }
    if ctx.plain && ctx.gvr == Gvr::nodes() && !ctx.read_only && node_shell_enabled(ctx) {
        return vec![KeyHint::new("s", "node shell")];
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
            .pointer("/metadata/annotations/kubectl.kubernetes.io~1default-container")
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
    if ctx.read_only {
        return io.error(format!("read-only mode: {} is disabled", mode.label()));
    }
    let label = format!("{ns}/{pod}");
    let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
        kube::Api::namespaced(ctx.client.clone(), ns);
    let object = match api.get(pod).await {
        Ok(p) => serde_json::to_value(p).unwrap_or_default(),
        Err(e) => return io.error(format!("{label}: {e}")),
    };
    let phase = object.pointer("/status/phase").and_then(Value::as_str);
    if phase != Some("Running") {
        return io.error(format!(
            "{label} is not running (phase {})",
            phase.unwrap_or("unknown")
        ));
    }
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
    io.ui(UiCmd::ReapplyTitle);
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
    io.ui(UiCmd::ReapplyTitle);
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

async fn node_shell(ctx: &ViewCtx, rt: &Runtime, io: &Io, node: &str) {
    if ctx.read_only {
        return io.error("read-only mode: node shell is disabled");
    }
    if !node_shell_enabled(ctx) {
        return io.error("node shell is disabled (set featureGates.nodeShell for this context)");
    }
    let cfg = shell_pod_config(ctx.exec.settings.shell_pod.as_ref());
    let ns = cfg.namespace.clone();
    if !allowed(ctx, io, "pods", &ns).await || !allowed(ctx, io, "pods/exec", &ns).await {
        return;
    }
    let confirm = TypeNameDialog::new(
        "Node shell",
        vec![
            format!("Run a privileged pod on node {node} (namespace {ns})."),
            "It has the node's PID and network namespaces and its filesystem.".to_owned(),
        ],
        node.to_owned(),
    );
    if io.ask(confirm).await.is_none() {
        return;
    }
    let shell = match create_with_progress(ctx, io, node, &cfg).await {
        Ok(s) => s,
        Err(e) => return io.error(format!("node shell on {node}: {e}")),
    };
    if !io.stale() {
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
    // Whatever happened above, the privileged pod goes away.
    if let Err(e) = delete_node_shell(&ctx.client, &shell).await {
        io.error(format!(
            "could not delete node shell pod {}/{}: {e}",
            shell.namespace, shell.pod
        ));
    }
}

async fn create_with_progress(
    ctx: &ViewCtx,
    io: &Io,
    node: &str,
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
                io.status(format!("launching node shell on {node}… {secs}s"));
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
        // Unix reads are polled, so the thread notices quickly.
        if cfg!(unix)
            && let Some(t) = self.thread.take()
        {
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

/// Blocking read.
// TODO(phase-2): a cancellable console read; on non-Unix the reader thread is
// left behind and takes the first key typed after the session.
#[cfg(not(unix))]
fn read_stdin(buf: &mut [u8]) -> io::Result<Option<usize>> {
    use std::io::Read as _;
    io::stdin().read(buf).map(Some)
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
    fn newlines_are_translated_without_a_tty() {
        assert_eq!(crlf(b"a\nb"), b"a\r\nb");
    }

    #[test]
    fn node_shell_is_off_without_a_context_config() {
        assert!(ExecSettings::default().context_config("c", "x").is_none());
        let dir = tempfile::tempdir().unwrap();
        let settings = ExecSettings {
            config_dir: Some(dir.path().to_owned()),
            ..ExecSettings::default()
        };
        assert!(settings.context_config("c", "x").is_none());
        let path = k9rs_config::import::context_config_path(dir.path(), "c", "x");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "k9s:\n  featureGates:\n    nodeShell: true\n").unwrap();
        assert!(
            settings
                .context_config("c", "x")
                .unwrap()
                .feature_gates
                .node_shell
        );
    }
}
