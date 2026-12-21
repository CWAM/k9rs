//! `cargo xtask e2e`: run the `k9rs-e2e` tests against a throwaway kind cluster.
//!
//! The same entrypoint is used locally and in CI. The user's `~/.kube/config` is never
//! touched: kind writes to `target/e2e/kubeconfig` and only child processes see it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Default kind cluster name (also the fixtures namespace).
pub const DEFAULT_NAME: &str = "k9rs-e2e";
/// Namespace created by `tests/e2e/fixtures/00-namespace.yaml`.
pub const NAMESPACE: &str = "k9rs-e2e";

/// Set by the Ctrl-C handler. Children get SIGINT too, so steps fail fast and cleanup runs.
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

const USAGE: &str = "usage: cargo xtask e2e [OPTIONS] [-- <extra cargo test args>]

  --keep               keep the cluster after the run (default: delete)
  --reuse              reuse the cluster if it already exists (never deleted unless we created it)
  --name <NAME>        kind cluster name (default: k9rs-e2e)
  --image <IMAGE>      node image, e.g. kindest/node:v1.34.0 (default: kind's default)
  --runtime <RT>       container runtime: docker | podman (default: auto-detect)
  --with-metrics       also install the vendored metrics-server (tests/e2e/addons)
  --timeout <SECS>     wait timeout for fixtures to become ready (default: 180)
  -h, --help           show this help";

/// Container runtime used by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    /// Docker Desktop, `OrbStack`, colima, dockerd.
    Docker,
    /// Podman (uses `KIND_EXPERIMENTAL_PROVIDER=podman`).
    Podman,
}

impl Runtime {
    /// Name of the CLI binary.
    pub fn bin(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }

    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "docker" => Ok(Self::Docker),
            "podman" => Ok(Self::Podman),
            other => Err(format!(
                "unknown runtime `{other}` (expected docker or podman)"
            )),
        }
    }
}

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opts {
    /// Keep the cluster afterwards.
    pub keep: bool,
    /// Reuse an existing cluster.
    pub reuse: bool,
    /// Install metrics-server.
    pub with_metrics: bool,
    /// kind cluster name.
    pub name: String,
    /// Node image override.
    pub image: Option<String>,
    /// Explicit runtime, else auto-detected.
    pub runtime: Option<Runtime>,
    /// Readiness timeout in seconds.
    pub timeout_secs: u64,
    /// Arguments after `--`, passed to `cargo test`.
    pub extra: Vec<String>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            keep: false,
            reuse: false,
            with_metrics: false,
            name: DEFAULT_NAME.into(),
            image: None,
            runtime: None,
            timeout_secs: 180,
            extra: Vec::new(),
        }
    }
}

/// Take the value of `--flag value` / `--flag=value`.
pub(crate) fn flag_value(
    args: &[String],
    i: &mut usize,
    flag: &str,
    inline: Option<&str>,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_owned());
    }
    *i += 1;
    args.get(*i)
        .filter(|v| !v.starts_with("--"))
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))
}

/// kind cluster names: lowercase alphanumerics and `-`, not starting/ending with `-`.
pub fn valid_cluster_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 50
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Parse `cargo xtask e2e` arguments (everything after `e2e`).
pub fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (arg, None),
        };
        match flag {
            "--" => {
                o.extra = args[i + 1..].to_vec();
                break;
            }
            "--keep" => o.keep = true,
            "--reuse" => o.reuse = true,
            "--with-metrics" => o.with_metrics = true,
            "--name" => o.name = flag_value(args, &mut i, flag, inline)?,
            "--image" => o.image = Some(flag_value(args, &mut i, flag, inline)?),
            "--runtime" => {
                o.runtime = Some(Runtime::parse(&flag_value(args, &mut i, flag, inline)?)?);
            }
            "--timeout" => {
                let v = flag_value(args, &mut i, flag, inline)?;
                o.timeout_secs = v
                    .parse()
                    .map_err(|_| format!("--timeout: `{v}` is not a number"))?;
            }
            other => return Err(format!("unknown option `{other}`")),
        }
        i += 1;
    }
    if !valid_cluster_name(&o.name) {
        return Err(format!(
            "invalid cluster name `{}` (lowercase letters, digits and `-` only)",
            o.name
        ));
    }
    Ok(o)
}

/// A tool that is not installed, with a hint on how to get it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// Binary name.
    pub tool: String,
    /// Human install hint.
    pub hint: String,
}

/// How to install `tool` on `os` (`std::env::consts::OS` values).
pub fn install_hint(tool: &str, os: &str) -> String {
    let mac = os == "macos";
    match tool {
        "kind" if mac => "brew install kind".into(),
        "kind" => "https://kind.sigs.k8s.io/docs/user/quick-start/#installation (or `go install sigs.k8s.io/kind@latest`)".into(),
        "kubectl" if mac => "brew install kubectl".into(),
        "kubectl" => "https://kubernetes.io/docs/tasks/tools/#kubectl".into(),
        "kwokctl" if mac => "brew install kwok".into(),
        "kwokctl" => "https://kwok.sigs.k8s.io/docs/user/installation/".into(),
        "docker" if mac => "install Docker Desktop, or OrbStack (`brew install orbstack`), or colima (`brew install colima docker && colima start`)".into(),
        "docker" => "https://docs.docker.com/engine/install/".into(),
        "podman" if mac => "brew install podman && podman machine init && podman machine start".into(),
        "podman" => "https://podman.io/docs/installation".into(),
        other => format!("install `{other}` and put it on PATH"),
    }
}

/// Which of `tools` are not found by `which`.
pub fn missing_tools(which: &dyn Fn(&str) -> bool, tools: &[&str], os: &str) -> Vec<Missing> {
    tools
        .iter()
        .filter(|t| !which(t))
        .map(|t| Missing {
            tool: (*t).to_owned(),
            hint: install_hint(t, os),
        })
        .collect()
}

/// Pick the runtime: explicit choice wins, else docker if installed, else podman, else docker
/// (so that the prerequisite check reports docker as missing).
pub fn choose_runtime(explicit: Option<Runtime>, which: &dyn Fn(&str) -> bool) -> Runtime {
    explicit.unwrap_or_else(|| {
        if which("docker") || !which("podman") {
            Runtime::Docker
        } else {
            Runtime::Podman
        }
    })
}

/// Look for `tool` in the given `PATH` value.
pub fn which_in(tool: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| {
        let cand = dir.join(tool);
        if cand.is_file() {
            return Some(cand);
        }
        let exe = dir.join(format!("{tool}.exe"));
        exe.is_file().then_some(exe)
    })
}

/// `which` against the real `PATH`.
pub fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| which_in(tool, &p).is_some())
}

/// Does the output of `kind get clusters` list `name`?
pub fn cluster_exists(output: &str, name: &str) -> bool {
    output.lines().any(|l| l.trim() == name)
}

/// kubeconfig location for a run: `<root>/target/e2e/kubeconfig`.
pub fn kubeconfig_path(root: &Path) -> PathBuf {
    root.join("target").join("e2e").join("kubeconfig")
}

/// The kubectl context kind creates for cluster `name`.
pub fn kind_context(name: &str) -> String {
    format!("kind-{name}")
}

/// Arguments for `kind create cluster`.
pub fn kind_create_args(o: &Opts, config: &Path, kubeconfig: &Path) -> Vec<String> {
    let mut a = vec![
        "create".into(),
        "cluster".into(),
        "--name".into(),
        o.name.clone(),
        "--config".into(),
        config.display().to_string(),
        "--kubeconfig".into(),
        kubeconfig.display().to_string(),
        "--wait".into(),
        "120s".into(),
    ];
    if let Some(img) = &o.image {
        a.push("--image".into());
        a.push(img.clone());
    }
    a
}

/// Arguments for `kind delete cluster`.
pub fn kind_delete_args(name: &str, kubeconfig: &Path) -> Vec<String> {
    vec![
        "delete".into(),
        "cluster".into(),
        "--name".into(),
        name.into(),
        "--kubeconfig".into(),
        kubeconfig.display().to_string(),
    ]
}

/// Arguments for `kubectl`, pinned to the e2e kubeconfig and context.
pub fn kubectl_args(kubeconfig: &Path, name: &str, rest: &[&str]) -> Vec<String> {
    let mut a = vec![
        "--kubeconfig".into(),
        kubeconfig.display().to_string(),
        "--context".into(),
        kind_context(name),
    ];
    a.extend(rest.iter().map(|s| (*s).to_owned()));
    a
}

/// `*.yaml` / `*.yml` files in `dir`, sorted by name (numeric prefixes define apply order).
pub fn fixture_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("yaml" | "yml")))
        .collect();
    v.sort();
    Ok(v)
}

/// Does applying this fixture define CRDs we must wait for? (File name contains `crd`.)
pub fn defines_crds(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().contains("crd"))
}

/// Step timings for the end-of-run summary.
#[derive(Debug, Default)]
pub struct Timings(Vec<(String, Duration)>);

impl Timings {
    /// Run `f`, recording how long it took under `label`.
    pub fn time<T>(&mut self, label: &str, f: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let out = f();
        self.0.push((label.to_owned(), start.elapsed()));
        out
    }

    /// Multi-line summary table.
    pub fn render(&self) -> String {
        let width = self.0.iter().map(|(l, _)| l.len()).max().unwrap_or(0);
        let mut s = String::new();
        let mut total = Duration::ZERO;
        for (label, d) in &self.0 {
            total += *d;
            let _ = writeln!(s, "  {label:<width$}  {:>7.1}s", d.as_secs_f64());
        }
        let _ = write!(s, "  {:<width$}  {:>7.1}s", "total", total.as_secs_f64());
        s
    }
}

/// Run a prepared command, turning spawn/exit failures into readable messages.
pub fn run_step(cmd: &mut Command, label: &str) -> Result<(), String> {
    if INTERRUPTED.load(Ordering::SeqCst) {
        return Err("interrupted".into());
    }
    let prog = cmd.get_program().to_string_lossy().into_owned();
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) if INTERRUPTED.load(Ordering::SeqCst) => {
            Err(format!("interrupted during {label} ({s})"))
        }
        Ok(s) => Err(format!(
            "{label} failed ({s}): `{prog}` exited unsuccessfully"
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("{label}: `{prog}` not found on PATH"))
        }
        Err(e) => Err(format!("{label}: cannot run `{prog}`: {e}")),
    }
}

/// Where the workspace root is (xtask lives in `<root>/xtask`).
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Install a Ctrl-C handler that only records the interrupt (children receive SIGINT too).
pub fn install_ctrlc() {
    if let Err(e) = ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::SeqCst)) {
        eprintln!(
            "xtask: cannot install Ctrl-C handler ({e}); cleanup on interrupt is best-effort"
        );
    }
}

/// Everything needed to talk to the cluster.
struct Cluster {
    runtime: Runtime,
    name: String,
    kubeconfig: PathBuf,
}

impl Cluster {
    fn kind(&self, args: &[String]) -> Command {
        let mut c = Command::new("kind");
        c.args(args);
        if self.runtime == Runtime::Podman {
            c.env("KIND_EXPERIMENTAL_PROVIDER", "podman");
        }
        c
    }

    fn kubectl(&self, rest: &[&str]) -> Command {
        let mut c = Command::new("kubectl");
        c.args(kubectl_args(&self.kubeconfig, &self.name, rest));
        c
    }

    fn exists(&self) -> Result<bool, String> {
        let out = self
            .kind(&["get".into(), "clusters".into()])
            .stderr(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run `kind get clusters`: {e}"))?;
        Ok(cluster_exists(
            &String::from_utf8_lossy(&out.stdout),
            &self.name,
        ))
    }

    fn delete(&self) {
        eprintln!("==> kind delete cluster --name {}", self.name);
        let args = kind_delete_args(&self.name, &self.kubeconfig);
        if let Err(e) = run_step(&mut self.kind(&args), "kind delete") {
            eprintln!(
                "xtask e2e: could not delete the cluster: {e}\n  clean up manually: kind delete cluster --name {}",
                self.name
            );
        }
    }
}

/// Deletes the cluster on drop (success, failure, panic or Ctrl-C) when armed.
struct DeleteGuard<'a> {
    cluster: &'a Cluster,
    armed: bool,
}

impl Drop for DeleteGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.cluster.delete();
        }
    }
}

fn ensure_runtime_ready(rt: Runtime) -> Result<(), String> {
    let ok = Command::new(rt.bin())
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        return Ok(());
    }
    let start = match rt {
        Runtime::Docker => "start Docker Desktop, `orb start` (OrbStack) or `colima start`",
        Runtime::Podman => "run `podman machine start` (macOS) and retry with `--runtime podman`",
    };
    Err(format!(
        "`{} info` failed: the container runtime is not running. {start}",
        rt.bin()
    ))
}

fn check_prereqs(runtime: Runtime) -> Result<(), String> {
    let missing = missing_tools(
        &on_path,
        &["kind", "kubectl", runtime.bin()],
        std::env::consts::OS,
    );
    if missing.is_empty() {
        return Ok(());
    }
    let mut msg = String::from("missing prerequisites:\n");
    for m in missing {
        let _ = writeln!(msg, "  - {}: {}", m.tool, m.hint);
    }
    Err(msg.trim_end().to_owned())
}

fn apply_fixtures(c: &Cluster, root: &Path, o: &Opts, t: &mut Timings) -> Result<(), String> {
    let dir = root.join("tests/e2e/fixtures");
    let files = fixture_files(&dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    if files.is_empty() {
        return Err(format!("no fixtures found in {}", dir.display()));
    }
    t.time("apply fixtures", || {
        for f in &files {
            let path = f.display().to_string();
            // `kubectl apply` is idempotent, so a retry covers brief API/CRD races.
            let mut last = Ok(());
            for attempt in 0..3 {
                if attempt > 0 {
                    std::thread::sleep(Duration::from_secs(2));
                }
                last = run_step(
                    &mut c.kubectl(&["apply", "-f", &path]),
                    &format!("kubectl apply {path}"),
                );
                if last.is_ok() {
                    break;
                }
            }
            last?;
            if defines_crds(f) {
                run_step(
                    &mut c.kubectl(&[
                        "wait",
                        "--for=condition=Established",
                        "crd/widgets.e2e.k9rs.dev",
                        "--timeout=60s",
                    ]),
                    "wait for CRD",
                )?;
            }
        }
        Ok::<(), String>(())
    })?;
    let to = format!("--timeout={}s", o.timeout_secs);
    t.time("wait ready", || {
        run_step(
            &mut c.kubectl(&[
                "wait",
                "--for=condition=Available",
                "deployment/web",
                "-n",
                NAMESPACE,
                &to,
            ]),
            "wait for deployment/web",
        )?;
        run_step(
            &mut c.kubectl(&[
                "wait",
                "--for=condition=Complete",
                "job/done",
                "-n",
                NAMESPACE,
                &to,
            ]),
            "wait for job/done",
        )
    })
}

fn install_metrics(c: &Cluster, root: &Path, o: &Opts, t: &mut Timings) -> Result<(), String> {
    let manifest = root
        .join("tests/e2e/addons/metrics-server.yaml")
        .display()
        .to_string();
    let to = format!("--timeout={}s", o.timeout_secs);
    t.time("metrics-server", || {
        run_step(
            &mut c.kubectl(&["apply", "-f", &manifest]),
            "apply metrics-server",
        )?;
        run_step(
            &mut c.kubectl(&[
                "wait",
                "--for=condition=Available",
                "deployment/metrics-server",
                "-n",
                "kube-system",
                &to,
            ]),
            "wait for metrics-server",
        )
    })
}

fn cargo_test(c: &Cluster, o: &Opts, root: &Path) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(root)
        .args(["test", "-p", "k9rs-e2e"])
        .args(&o.extra)
        .env("KUBECONFIG", &c.kubeconfig)
        .env("K9RS_E2E_KUBECONFIG", &c.kubeconfig);
    run_step(&mut cmd, "cargo test -p k9rs-e2e")
}

fn execute(o: &Opts, t: &mut Timings) -> Result<(), String> {
    let runtime = choose_runtime(o.runtime, &on_path);
    check_prereqs(runtime)?;
    ensure_runtime_ready(runtime)?;

    let root = workspace_root();
    let kubeconfig = kubeconfig_path(&root);
    if let Some(dir) = kubeconfig.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let cluster = Cluster {
        runtime,
        name: o.name.clone(),
        kubeconfig,
    };

    let existed = cluster.exists()?;
    if existed && !o.reuse {
        return Err(format!(
            "kind cluster `{0}` already exists. Re-run with --reuse, pick another --name, or remove it: kind delete cluster --name {0}",
            o.name
        ));
    }
    // Only delete clusters we created (a reused cluster is the user's to keep).
    let guard = DeleteGuard {
        cluster: &cluster,
        armed: !o.keep && !existed,
    };

    if existed {
        t.time("export kubeconfig", || {
            let args = [
                "export",
                "kubeconfig",
                "--name",
                &o.name,
                "--kubeconfig",
                &cluster.kubeconfig.display().to_string(),
            ]
            .map(String::from);
            run_step(&mut cluster.kind(&args), "kind export kubeconfig")
        })?;
    } else {
        let cfg = root.join("tests/e2e/kind.yaml");
        let args = kind_create_args(o, &cfg, &cluster.kubeconfig);
        eprintln!("==> kind {}", args.join(" "));
        t.time("create cluster", || {
            run_step(&mut cluster.kind(&args), "kind create cluster")
        })?;
    }

    apply_fixtures(&cluster, &root, o, t)?;
    if o.with_metrics {
        install_metrics(&cluster, &root, o, t)?;
    }
    eprintln!("==> cargo test -p k9rs-e2e {}", o.extra.join(" "));
    let result = t.time("cargo test", || cargo_test(&cluster, o, &root));

    if o.keep || existed {
        eprintln!(
            "xtask e2e: cluster `{}` kept. Use it with:\n  export KUBECONFIG={}\n  delete: kind delete cluster --name {}",
            o.name,
            cluster.kubeconfig.display(),
            o.name
        );
    }
    t.time("cleanup", || drop(guard));
    result
}

/// Entry point for `cargo xtask e2e <args>`.
pub fn run(args: &[String]) -> ExitCode {
    if args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "-h" || a == "--help")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("xtask e2e: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    install_ctrlc();
    let mut timings = Timings::default();
    let result = execute(&opts, &mut timings);
    eprintln!("\nxtask e2e timings:\n{}", timings.render());
    match result {
        Ok(()) => {
            eprintln!("xtask e2e: PASSED");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("xtask e2e: FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn defaults() {
        assert_eq!(parse_args(&[]).unwrap(), Opts::default());
    }

    #[test]
    fn parses_all_flags() {
        let o = parse_args(&args(&[
            "--keep",
            "--reuse",
            "--with-metrics",
            "--name",
            "foo",
            "--image=kindest/node:v1.34.0",
            "--runtime",
            "podman",
            "--timeout",
            "30",
            "--",
            "--nocapture",
            "pods",
        ]))
        .unwrap();
        assert!(o.keep && o.reuse && o.with_metrics);
        assert_eq!(o.name, "foo");
        assert_eq!(o.image.as_deref(), Some("kindest/node:v1.34.0"));
        assert_eq!(o.runtime, Some(Runtime::Podman));
        assert_eq!(o.timeout_secs, 30);
        assert_eq!(o.extra, ["--nocapture", "pods"]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse_args(&args(&["--bogus"])).is_err());
        assert!(parse_args(&args(&["--name"])).is_err());
        assert!(parse_args(&args(&["--name", "Bad_Name"])).is_err());
        assert!(parse_args(&args(&["--runtime", "lxc"])).is_err());
        assert!(parse_args(&args(&["--timeout", "soon"])).is_err());
    }

    #[test]
    fn cluster_names() {
        assert!(valid_cluster_name("k9rs-e2e"));
        assert!(!valid_cluster_name(""));
        assert!(!valid_cluster_name("-x"));
        assert!(!valid_cluster_name("A"));
    }

    #[test]
    fn missing_tools_reports_hints() {
        let have = |t: &str| t == "kubectl";
        let m = missing_tools(&have, &["kind", "kubectl", "docker"], "macos");
        let tools: Vec<_> = m.iter().map(|m| m.tool.as_str()).collect();
        assert_eq!(tools, ["kind", "docker"]);
        assert_eq!(m[0].hint, "brew install kind");
        assert!(m[1].hint.contains("OrbStack"));
        assert!(install_hint("kind", "linux").starts_with("https://kind.sigs.k8s.io"));
        assert_eq!(install_hint("kwokctl", "macos"), "brew install kwok");
    }

    #[test]
    fn runtime_choice() {
        let both = |_: &str| true;
        let podman_only = |t: &str| t == "podman";
        let none = |_: &str| false;
        assert_eq!(choose_runtime(None, &both), Runtime::Docker);
        assert_eq!(choose_runtime(None, &podman_only), Runtime::Podman);
        assert_eq!(choose_runtime(None, &none), Runtime::Docker);
        assert_eq!(
            choose_runtime(Some(Runtime::Podman), &both),
            Runtime::Podman
        );
    }

    #[cfg(unix)]
    #[test]
    fn which_in_finds_sh() {
        assert!(which_in("sh", std::ffi::OsStr::new("/nonexistent:/bin:/usr/bin")).is_some());
        assert!(which_in("definitely-not-a-tool-xyz", std::ffi::OsStr::new("/bin")).is_none());
    }

    #[test]
    fn existing_cluster_detection() {
        assert!(cluster_exists("a\nk9rs-e2e\n", "k9rs-e2e"));
        assert!(!cluster_exists("k9rs-e2e-2\n", "k9rs-e2e"));
        assert!(!cluster_exists("No kind clusters found.\n", "k9rs-e2e"));
    }

    #[test]
    fn kind_commands() {
        let o = Opts {
            image: Some("kindest/node:v1".into()),
            ..Opts::default()
        };
        let a = kind_create_args(
            &o,
            Path::new("/r/kind.yaml"),
            Path::new("/r/target/e2e/kubeconfig"),
        );
        assert_eq!(&a[..4], ["create", "cluster", "--name", "k9rs-e2e"]);
        assert!(
            a.windows(2)
                .any(|w| w == ["--kubeconfig", "/r/target/e2e/kubeconfig"])
        );
        assert!(a.windows(2).any(|w| w == ["--image", "kindest/node:v1"]));
        let d = kind_delete_args("x", Path::new("/kc"));
        assert_eq!(
            d,
            ["delete", "cluster", "--name", "x", "--kubeconfig", "/kc"]
        );
        let k = kubectl_args(Path::new("/kc"), "x", &["get", "pods"]);
        assert_eq!(
            k,
            ["--kubeconfig", "/kc", "--context", "kind-x", "get", "pods"]
        );
    }

    #[test]
    fn kubeconfig_never_in_home() {
        let p = kubeconfig_path(Path::new("/repo"));
        assert_eq!(p, Path::new("/repo/target/e2e/kubeconfig"));
    }

    #[test]
    fn real_fixtures_are_listed_in_order() {
        let dir = workspace_root().join("tests/e2e/fixtures");
        let files = fixture_files(&dir).unwrap();
        let names: Vec<_> = files
            .iter()
            .filter_map(|f| f.file_name()?.to_str())
            .collect();
        assert_eq!(names.first(), Some(&"00-namespace.yaml"));
        assert!(names.contains(&"30-crd.yaml") && names.contains(&"50-rbac.yaml"));
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        assert_eq!(files.iter().filter(|f| defines_crds(f)).count(), 1);
        assert!(workspace_root().join("tests/e2e/kind.yaml").is_file());
    }

    #[test]
    fn timings_render() {
        let mut t = Timings::default();
        t.time("a", || ());
        t.time("longer", || ());
        let r = t.render();
        assert!(r.contains("a     ") && r.contains("total"), "{r}");
    }

    #[test]
    fn missing_binary_has_clear_error() {
        let err = run_step(&mut Command::new("k9rs-no-such-binary"), "demo").unwrap_err();
        assert!(err.contains("not found on PATH"), "{err}");
    }
}
