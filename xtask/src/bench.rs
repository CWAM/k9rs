//! `cargo xtask bench`: scale benchmark against a KWOK cluster (fake nodes and pods).
//!
//! Creates `kwokctl` cluster `k9rs-bench` (kubeconfig in `$CARGO_TARGET_DIR/bench/kubeconfig`,
//! `target/` when the variable is unset), applies N nodes and M pods in batches, runs
//! `crates/k9rs-e2e/tests/it/bench.rs` in release mode and appends one JSON line to
//! `bench/results.jsonl` there.
//!
//! `--compare` runs k9s, k9rs and sofka on such a cluster instead
//! (`crates/k9rs-e2e/tests/it/compare.rs`, method in `docs/benchmark.md`). Idea from
//! sofka (<https://github.com/nklmilojevic/sofka>, scripts/benchmark-k9s.py @ 91ad233),
//! MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević: a KWOK cluster with pods and
//! `StatefulSet`s, each program in a pseudo-terminal, medians over rotated rounds. Written
//! anew.
//!
//! Every `kwokctl` call gets the throwaway kubeconfig, so your `~/.kube/config` is neither
//! read nor written. The cluster is deleted on success, on failure and on Ctrl-C, unless
//! `--keep` is given.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::demo::target_dir;
use crate::e2e::{
    INTERRUPTED, Timings, flag_value, install_ctrlc, missing_tools, on_path, run_step,
    valid_cluster_name, which_in, workspace_root,
};

const USAGE: &str = "usage: cargo xtask bench [OPTIONS] [-- <extra cargo test args>]

  --nodes <N>      fake nodes (default 20)
  --pods <N>       fake pods (default 50000)
  --batch <N>      objects per kubectl call (default 1000)
  --name <NAME>    kwok cluster name (default k9rs-bench)
  --runtime <RT>   kwokctl runtime: docker | podman | nerdctl | binary (default: kwokctl's)
  --keep           keep the cluster afterwards
  -h, --help       show this help

usage: cargo xtask bench --fake [--pods <N>[,<N>...]]

  Measures the release binary against the bundled fake API server (no cluster
  or container runtime needed). Default pod counts: 50000,100000.
  Results: target/bench/fake.jsonl and target/bench/fake.md.

usage: cargo xtask bench --fake --guard

  The regression guard: 20000 pods against generous budgets; fails when one is
  exceeded.

usage: cargo xtask bench --compare [OPTIONS] [-- <extra cargo test args>]

  Runs k9s, k9rs and sofka read-only on a KWOK cluster and compares start-up,
  memory, filtering and `:statefulsets` (docs/benchmark.md).
  --pods <N>          fake pods (default 1500)
  --runs <N>          measured rounds after one warm-up round (default 10)
  --tools <LIST>      any of k9s,k9rs,sofka (default all three)
  --statefulsets <N>  StatefulSets of 2 replicas each (default 5)
  --k9s <PATH>        k9s binary (default: `k9s` on PATH)
  --sofka <PATH>      sofka binary (default: $CARGO_TARGET_DIR/sofka/release/sofka,
                      then `sofka` on PATH)
  --keep              keep the cluster afterwards
  also --nodes, --batch, --name (default k9rs-compare) and --runtime as above.
  Results: $CARGO_TARGET_DIR/bench/compare-<pods>-<time>.json and .md.";

/// Number of namespaces the fake pods are spread over.
pub const NAMESPACES: usize = 10;

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opts {
    /// Fake node count.
    pub nodes: usize,
    /// Fake pod count.
    pub pods: usize,
    /// Objects per `kubectl create` call.
    pub batch: usize,
    /// kwok cluster name.
    pub name: String,
    /// kwokctl runtime override.
    pub runtime: Option<String>,
    /// Keep the cluster.
    pub keep: bool,
    /// Args after `--`.
    pub extra: Vec<String>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            nodes: 20,
            pods: 50_000,
            batch: 1000,
            name: "k9rs-bench".into(),
            runtime: None,
            keep: false,
            extra: Vec::new(),
        }
    }
}

/// Parse `cargo xtask bench` arguments.
pub fn parse_args(args: &[String]) -> Result<Opts, String> {
    parse_args_from(Opts::default(), args)
}

/// Parse `cargo xtask bench` arguments over the defaults in `o`.
fn parse_args_from(mut o: Opts, args: &[String]) -> Result<Opts, String> {
    let mut i = 0;
    let num = |v: String, flag: &str| -> Result<usize, String> {
        v.parse()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("{flag}: `{v}` must be a positive number"))
    };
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
            "--nodes" => o.nodes = num(flag_value(args, &mut i, flag, inline)?, flag)?,
            "--pods" => o.pods = num(flag_value(args, &mut i, flag, inline)?, flag)?,
            "--batch" => o.batch = num(flag_value(args, &mut i, flag, inline)?, flag)?,
            "--name" => o.name = flag_value(args, &mut i, flag, inline)?,
            "--runtime" => {
                let v = flag_value(args, &mut i, flag, inline)?;
                if !["docker", "podman", "nerdctl", "binary"].contains(&v.as_str()) {
                    return Err(format!("unknown runtime `{v}`"));
                }
                o.runtime = Some(v);
            }
            other => return Err(format!("unknown option `{other}`")),
        }
        i += 1;
    }
    if !valid_cluster_name(&o.name) {
        return Err(format!("invalid cluster name `{}`", o.name));
    }
    Ok(o)
}

/// Name of fake node `i`.
pub fn node_name(i: usize) -> String {
    format!("kwok-node-{i}")
}

/// Namespace of fake pod `i`.
pub fn namespace_name(i: usize) -> String {
    format!("bench-{}", i % NAMESPACES)
}

/// Manifest of fake node `i` (KWOK manages nodes carrying the `kwok.x-k8s.io/node` annotation).
pub fn node_manifest(i: usize) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Node",
        "metadata": {
            "name": node_name(i),
            "annotations": {"node.alpha.kubernetes.io/ttl": "0", "kwok.x-k8s.io/node": "fake"},
            "labels": {"type": "kwok", "kubernetes.io/hostname": node_name(i),
                       "kubernetes.io/os": "linux", "kubernetes.io/arch": "amd64"}
        },
        "status": {
            "allocatable": {"cpu": "32", "memory": "256Gi", "pods": "1000"},
            "capacity": {"cpu": "32", "memory": "256Gi", "pods": "1000"}
        }
    })
}

/// Manifest of fake pod `i`, pinned round-robin to one of `nodes` fake nodes.
pub fn pod_manifest(i: usize, nodes: usize) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {
            "name": format!("bench-pod-{i}"),
            "namespace": namespace_name(i),
            "labels": {"app": format!("app-{}", i % 100)}
        },
        "spec": {
            "nodeName": node_name(i % nodes.max(1)),
            "containers": [{"name": "main", "image": "fake:latest"}]
        }
    })
}

/// A `v1/List` of the objects produced by `make(i)` for `i` in `range`.
pub fn list_of(range: std::ops::Range<usize>, make: impl Fn(usize) -> Value) -> Value {
    json!({"apiVersion": "v1", "kind": "List", "items": range.map(make).collect::<Vec<_>>()})
}

/// Split `0..total` into consecutive ranges of at most `batch`.
pub fn batches(total: usize, batch: usize) -> Vec<std::ops::Range<usize>> {
    let batch = batch.max(1);
    (0..total)
        .step_by(batch)
        .map(|s| s..(s + batch).min(total))
        .collect()
}

/// `kwokctl create cluster` arguments.
pub fn kwok_create_args(o: &Opts, kubeconfig: &Path) -> Vec<String> {
    let mut a = vec![
        "create".into(),
        "cluster".into(),
        "--name".into(),
        o.name.clone(),
        "--kubeconfig".into(),
        kubeconfig.display().to_string(),
        "--wait".into(),
        "120s".into(),
    ];
    if let Some(rt) = &o.runtime {
        a.push("--runtime".into());
        a.push(rt.clone());
    }
    a
}

/// `kwokctl delete cluster` arguments. With `--kubeconfig`, kwokctl removes the cluster's
/// context from the throwaway file instead of from `~/.kube/config`.
pub fn kwok_delete_args(name: &str, kubeconfig: &Path) -> Vec<String> {
    vec![
        "delete".into(),
        "cluster".into(),
        "--name".into(),
        name.to_owned(),
        "--kubeconfig".into(),
        kubeconfig.display().to_string(),
    ]
}

/// Does kwokctl already know a cluster called `name`? Read from its work directory
/// (`$KWOK_WORKDIR`, else `~/.kwok`): `kwokctl get clusters` takes no `--kubeconfig`.
fn kwok_cluster_exists(name: &str) -> bool {
    let workdir = std::env::var_os("KWOK_WORKDIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".kwok")));
    workdir.is_some_and(|w| w.join("clusters").join(name).exists())
}

/// A KWOK cluster this run created. Dropping it deletes the cluster (on success, on
/// failure, on a panic and after Ctrl-C) unless it is kept.
struct KwokCluster {
    name: String,
    kubeconfig: PathBuf,
    keep: bool,
}

impl KwokCluster {
    /// Create the cluster of `o` with its kubeconfig at `kubeconfig`. Refuses a name that
    /// kwokctl already knows, so that only clusters made here are ever deleted.
    fn create(o: &Opts, kubeconfig: &Path, t: &mut Timings) -> Result<Self, String> {
        if kwok_cluster_exists(&o.name) {
            return Err(format!(
                "a kwok cluster named `{0}` already exists; pick another --name or delete it: \
                 kwokctl delete cluster --name {0} --kubeconfig <its kubeconfig>",
                o.name
            ));
        }
        let _ = std::fs::remove_file(kubeconfig);
        let args = kwok_create_args(o, kubeconfig);
        eprintln!("==> kwokctl {}", args.join(" "));
        let cluster = Self {
            name: o.name.clone(),
            kubeconfig: kubeconfig.to_path_buf(),
            keep: o.keep,
        };
        // Armed before creating: a half-made cluster is deleted too.
        t.time("create cluster", || {
            run_step(
                Command::new("kwokctl").args(&args),
                "kwokctl create cluster",
            )
        })?;
        Ok(cluster)
    }
}

impl Drop for KwokCluster {
    fn drop(&mut self) {
        if self.keep {
            eprintln!(
                "xtask bench: cluster `{}` kept. Use it with:\n  export KUBECONFIG={}\n  delete: kwokctl {}",
                self.name,
                self.kubeconfig.display(),
                kwok_delete_args(&self.name, &self.kubeconfig).join(" ")
            );
            return;
        }
        let args = kwok_delete_args(&self.name, &self.kubeconfig);
        eprintln!("==> kwokctl {}", args.join(" "));
        // Not `run_step`: it starts nothing after Ctrl-C, and this must run then.
        match Command::new("kwokctl").args(&args).status() {
            Ok(s) if s.success() => {}
            other => eprintln!(
                "xtask bench: could not delete the cluster ({other:?}); clean up with: kwokctl {}",
                args.join(" ")
            ),
        }
    }
}

fn kubectl(kubeconfig: &Path, rest: &[&str]) -> Command {
    let mut c = Command::new("kubectl");
    c.arg("--kubeconfig").arg(kubeconfig).args(rest);
    c
}

fn create_from_stdin(kubeconfig: &Path, doc: &Value, label: &str) -> Result<(), String> {
    let mut child = kubectl(kubeconfig, &["create", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("{label}: cannot run kubectl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(doc.to_string().as_bytes())
            .map_err(|e| format!("{label}: {e}"))?;
    }
    let status = child.wait().map_err(|e| format!("{label}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} failed ({status})"))
    }
}

fn create_namespaces_and_nodes(o: &Opts, kc: &Path) -> Result<(), String> {
    let namespaces = json!({"apiVersion": "v1", "kind": "List", "items":
        (0..NAMESPACES).map(|i| json!({"apiVersion": "v1", "kind": "Namespace",
            "metadata": {"name": format!("bench-{i}")}})).collect::<Vec<_>>()});
    create_from_stdin(kc, &namespaces, "create namespaces")?;
    create_from_stdin(kc, &list_of(0..o.nodes, node_manifest), "create nodes")
}

fn create_pods(o: &Opts, kc: &Path) -> Result<(), String> {
    for r in batches(o.pods, o.batch) {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err("interrupted".into());
        }
        eprintln!("    pods {}..{}", r.start, r.end);
        create_from_stdin(
            kc,
            &list_of(r.clone(), |i| pod_manifest(i, o.nodes)),
            "create pods",
        )?;
    }
    Ok(())
}

fn execute(o: &Opts, t: &mut Timings) -> Result<(), String> {
    check_kwok_tools()?;
    let root = workspace_root();
    let dir: PathBuf = target_dir(&root).join("bench");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let kc = dir.join("kubeconfig");

    let cluster = KwokCluster::create(o, &kc, t)?;
    let result = (|| {
        t.time("populate", || {
            create_namespaces_and_nodes(o, &kc)?;
            create_pods(o, &kc)
        })?;
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        t.time("cargo test (release)", || {
            run_step(
                Command::new(cargo)
                    .current_dir(&root)
                    .args(["test", "--release", "-p", "k9rs-e2e", "--test", "it"])
                    .args(&o.extra)
                    .args(["--", "--nocapture", "bench::"])
                    .env("K9RS_BENCH_KUBECONFIG", &kc)
                    .env("K9RS_BENCH_OUT", dir.join("results.jsonl"))
                    .env("K9RS_BENCH_PODS", o.pods.to_string())
                    .env("K9RS_BENCH_NODES", o.nodes.to_string()),
                "bench test",
            )
        })
    })();
    t.time("cleanup", || drop(cluster));
    result
}

/// The pod counts of `--fake` arguments (`--fake [--pods N[,N...]]`).
pub fn parse_fake_args(args: &[String]) -> Result<String, String> {
    let mut pods = "50000,100000".to_owned();
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = match args[i].split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (args[i].as_str(), None),
        };
        match flag {
            "--fake" => {}
            "--pods" => pods = flag_value(args, &mut i, flag, inline)?,
            other => return Err(format!("unknown option `{other}` with --fake")),
        }
        i += 1;
    }
    // The harness needs more rows than fit on screen and above the async threshold.
    let ok = |v: &str| v.parse::<usize>().is_ok_and(|n| n >= 5000);
    if pods.split(',').all(ok) {
        Ok(pods)
    } else {
        Err(format!("--pods: `{pods}` must be numbers of at least 5000"))
    }
}

/// The test of `k9rs-e2e`'s `scale` that `--fake` arguments ask for.
fn fake_test(args: &[String]) -> Result<(&'static str, String), String> {
    let guard = args.iter().any(|a| a == "--guard");
    let rest: Vec<String> = args.iter().filter(|a| *a != "--guard").cloned().collect();
    if guard && rest.iter().any(|a| a.starts_with("--pods")) {
        return Err("--guard has its own pod count; drop --pods".into());
    }
    let pods = parse_fake_args(&rest)?;
    let test = if guard {
        "regression_budgets"
    } else {
        "scale_report"
    };
    Ok((test, pods))
}

/// `cargo xtask bench --fake`: the scale test of `k9rs-e2e`, in release mode.
fn execute_fake(test: &str, pods: &str) -> Result<(), String> {
    let root = workspace_root();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    run_step(
        Command::new(cargo)
            .current_dir(&root)
            .args(["test", "--release", "-p", "k9rs-e2e", "--test", "it"])
            .args(["--", "--ignored", "--nocapture"])
            .arg(format!("scale::{test}"))
            .env("K9RS_SCALE_PODS", pods)
            .env("K9RS_BENCH_OUT", root.join("target").join("bench")),
        "scale benchmark",
    )
}

/// The programs `--compare` knows.
const COMPARE_TOOLS: [&str; 3] = ["k9s", "k9rs", "sofka"];

/// `cargo xtask bench --compare` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareOpts {
    /// Cluster and pods (`--pods` defaults to 1500 here, the cluster name to `k9rs-compare`).
    pub kwok: Opts,
    /// Measured rounds (one warm-up round comes first).
    pub runs: usize,
    /// Programs to compare.
    pub tools: Vec<String>,
    /// `StatefulSet`s of two replicas each.
    pub statefulsets: usize,
    /// The k9s binary, if given.
    pub k9s: Option<PathBuf>,
    /// The sofka binary, if given.
    pub sofka: Option<PathBuf>,
}

/// Parse `cargo xtask bench --compare` arguments.
pub fn parse_compare_args(args: &[String]) -> Result<CompareOpts, String> {
    let base = Opts {
        pods: 1500,
        name: "k9rs-compare".into(),
        ..Opts::default()
    };
    let (mut runs, mut statefulsets) = (10, 5);
    let (mut k9s, mut sofka) = (None, None);
    let mut tools: Vec<String> = COMPARE_TOOLS.map(String::from).to_vec();
    let mut rest = Vec::new();
    let num = |v: String, flag: &str| -> Result<usize, String> {
        v.parse()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("{flag}: `{v}` must be a positive number"))
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            rest.extend_from_slice(&args[i..]);
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (arg, None),
        };
        match flag {
            "--compare" => {}
            "--runs" => runs = num(flag_value(args, &mut i, flag, inline)?, flag)?,
            "--statefulsets" => statefulsets = num(flag_value(args, &mut i, flag, inline)?, flag)?,
            "--k9s" => k9s = Some(PathBuf::from(flag_value(args, &mut i, flag, inline)?)),
            "--sofka" => sofka = Some(PathBuf::from(flag_value(args, &mut i, flag, inline)?)),
            "--tools" => {
                let v = flag_value(args, &mut i, flag, inline)?;
                tools = v
                    .split(',')
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(String::from)
                    .collect();
                if let Some(bad) = tools.iter().find(|t| !COMPARE_TOOLS.contains(&t.as_str())) {
                    return Err(format!("--tools: unknown tool `{bad}` (k9s, k9rs, sofka)"));
                }
                if tools.is_empty() {
                    return Err("--tools: no tools given".into());
                }
            }
            _ => rest.push(args[i].clone()),
        }
        i += 1;
    }
    Ok(CompareOpts {
        kwok: parse_args_from(base, &rest)?,
        runs,
        tools,
        statefulsets,
        k9s,
        sofka,
    })
}

/// Manifest of `StatefulSet` `i`: two replicas in namespace `bench-<i>`, scheduled onto the
/// fake nodes by the scheduler (KWOK runs the controllers and marks the pods running).
pub fn statefulset_manifest(i: usize) -> Value {
    let name = format!("bench-sts-{i}");
    json!({
        "apiVersion": "apps/v1", "kind": "StatefulSet",
        "metadata": {"name": name, "namespace": namespace_name(i)},
        "spec": {
            "replicas": 2,
            "serviceName": name,
            "selector": {"matchLabels": {"app": name}},
            "template": {
                "metadata": {"labels": {"app": name}},
                "spec": {"containers": [{"name": "main", "image": "fake:latest"}]}
            }
        }
    })
}

/// SHA-256, size and modification time of a file, to show that it did not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// Lower-case hex SHA-256; `None` when the file does not exist.
    pub sha256: Option<String>,
    /// Modification time, nanoseconds since the Unix epoch.
    pub mtime_ns: Option<u128>,
    /// Size in bytes.
    pub len: Option<u64>,
}

impl Fingerprint {
    /// Fingerprint of the file at `path` (all `None` when it is missing).
    pub fn of(path: &Path) -> Result<Self, String> {
        use sha2::Digest as _;
        use std::fmt::Write as _;
        let Ok(meta) = std::fs::metadata(path) else {
            return Ok(Self {
                sha256: None,
                mtime_ns: None,
                len: None,
            });
        };
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let digest = sha2::Sha256::digest(&bytes);
        Ok(Self {
            sha256: Some(digest.iter().fold(String::new(), |mut hex, b| {
                let _ = write!(hex, "{b:02x}");
                hex
            })),
            mtime_ns: meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos()),
            len: Some(meta.len()),
        })
    }

    fn to_json(&self) -> Value {
        json!({"sha256": self.sha256, "mtime_ns": self.mtime_ns.map(|n| n.to_string()), "bytes": self.len})
    }
}

/// `~/.kube/config`, which the benchmark must leave alone.
fn home_kubeconfig() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".kube").join("config"))
}

/// Wait until at least `want` pods are `Running`, polling every few seconds.
fn wait_running(kc: &Path, want: usize, timeout: Duration) -> Result<(), String> {
    let start = Instant::now();
    let mut last = usize::MAX;
    loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err("interrupted".into());
        }
        let out = kubectl(
            kc,
            &[
                "get",
                "pods",
                "-A",
                "--no-headers",
                "-o",
                "custom-columns=P:.status.phase",
            ],
        )
        .output()
        .map_err(|e| format!("kubectl get pods: {e}"))?;
        let running = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.trim() == "Running")
            .count();
        if running >= want {
            return Ok(());
        }
        if running != last {
            eprintln!("    {running} of {want} pods running");
            last = running;
        }
        if start.elapsed() > timeout {
            return Err(format!(
                "only {running} of {want} pods running after {timeout:?}"
            ));
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// The binary of `tool`: the flag's value, else the default location, else `PATH`.
fn tool_binary(
    given: Option<&PathBuf>,
    default: Option<PathBuf>,
    name: &str,
) -> Result<PathBuf, String> {
    let found = given
        .cloned()
        .or_else(|| default.filter(|p| p.is_file()))
        .or_else(|| std::env::var_os("PATH").and_then(|p| which_in(name, &p)));
    match found {
        Some(p) if p.is_file() => Ok(p),
        Some(p) => Err(format!("{name}: {} is not a file", p.display())),
        None => Err(format!(
            "{name} not found: pass --{name} <PATH> or leave it out of --tools"
        )),
    }
}

/// `kwokctl` and `kubectl`, or what to install.
fn check_kwok_tools() -> Result<(), String> {
    let missing = missing_tools(&on_path, &["kwokctl", "kubectl"], std::env::consts::OS);
    if missing.is_empty() {
        return Ok(());
    }
    Err(missing
        .iter()
        .map(|m| format!("missing `{}`: {}", m.tool, m.hint))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// The k9s and sofka binaries `co` asks for.
fn compare_binaries(
    co: &CompareOpts,
    target: &Path,
) -> Result<(Option<PathBuf>, Option<PathBuf>), String> {
    let wants = |name: &str| co.tools.iter().any(|t| t == name);
    let k9s = wants("k9s")
        .then(|| tool_binary(co.k9s.as_ref(), None, "k9s"))
        .transpose()?;
    let sofka_default = target
        .join("sofka")
        .join("release")
        .join(format!("sofka{}", std::env::consts::EXE_SUFFIX));
    let sofka = wants("sofka")
        .then(|| tool_binary(co.sofka.as_ref(), Some(sofka_default), "sofka"))
        .transpose()?;
    Ok((k9s, sofka))
}

/// Build the release `k9rs` and the test binary, so that no build runs while measuring.
fn build_release(root: &Path, cargo: &str) -> Result<(), String> {
    run_step(
        Command::new(cargo)
            .current_dir(root)
            .args(["build", "--release", "-p", "k9rs"]),
        "cargo build --release -p k9rs",
    )?;
    run_step(
        Command::new(cargo).current_dir(root).args([
            "test",
            "--release",
            "-p",
            "k9rs-e2e",
            "--test",
            "it",
            "--no-run",
        ]),
        "cargo test --no-run",
    )
}

/// Namespaces, nodes, the `StatefulSet`s and the pods, then wait until all pods run.
fn populate_compare(co: &CompareOpts, kc: &Path) -> Result<(), String> {
    let o = &co.kwok;
    create_namespaces_and_nodes(o, kc)?;
    // StatefulSets first: their pods go through the scheduler, and the bulk pods
    // (bound to nodes directly) may fill the nodes' pod capacity.
    create_from_stdin(
        kc,
        &list_of(0..co.statefulsets, statefulset_manifest),
        "create statefulsets",
    )?;
    wait_running(kc, co.statefulsets * 2, Duration::from_mins(5))?;
    create_pods(o, kc)?;
    wait_running(kc, o.pods + co.statefulsets * 2, Duration::from_mins(30))
}

/// Add the fingerprints of `~/.kube/config` and the cluster's shape to the results.
fn annotate_results(
    out: &Path,
    co: &CompareOpts,
    before: Option<&Fingerprint>,
    after: Option<&Fingerprint>,
) -> Result<(), String> {
    let Ok(text) = std::fs::read_to_string(out) else {
        return Ok(());
    };
    let mut doc: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    doc["home_kubeconfig"] = json!({
        "before": before.map(Fingerprint::to_json),
        "after": after.map(Fingerprint::to_json),
        "unchanged": before == after,
    });
    doc["cluster"] = json!({
        "nodes": co.kwok.nodes,
        "statefulsets": co.statefulsets,
        "kwokctl": kwokctl_version(),
    });
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n";
    std::fs::write(out, text).map_err(|e| format!("{}: {e}", out.display()))
}

/// `cargo xtask bench --compare`.
fn execute_compare(co: &CompareOpts, t: &mut Timings) -> Result<PathBuf, String> {
    let o = &co.kwok;
    check_kwok_tools()?;
    let root = workspace_root();
    let target = target_dir(&root);
    let (k9s, sofka) = compare_binaries(co, &target)?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    t.time("build (release)", || build_release(&root, &cargo))?;

    let home_kc = home_kubeconfig();
    let before = home_kc.as_deref().map(Fingerprint::of).transpose()?;
    let dir = target.join("bench");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let out = dir.join(format!("compare-{}-{stamp}.json", o.pods));
    let kc = dir.join(format!("compare-{}.kubeconfig", o.name));

    let result = (|| {
        let cluster = KwokCluster::create(o, &kc, t)?;
        let run = (|| {
            let context = kubectl(&kc, &["config", "current-context"])
                .output()
                .map_err(|e| format!("kubectl config current-context: {e}"))
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())?;
            t.time("populate", || populate_compare(co, &kc))?;
            let mut test = Command::new(&cargo);
            test.current_dir(&root)
                .args(["test", "--release", "-p", "k9rs-e2e", "--test", "it"])
                .args(&o.extra)
                .args(["--", "--nocapture", "--test-threads=1", "compare::kwok"])
                .env("K9RS_COMPARE_KUBECONFIG", &kc)
                .env("K9RS_COMPARE_CONTEXT", &context)
                .env("K9RS_COMPARE_OUT", &out)
                .env("K9RS_COMPARE_RUNS", co.runs.to_string())
                .env("K9RS_COMPARE_TOOLS", co.tools.join(","));
            for (var, bin) in [("K9RS_COMPARE_K9S", &k9s), ("K9RS_COMPARE_SOFKA", &sofka)] {
                if let Some(p) = bin {
                    test.env(var, p);
                }
            }
            t.time("measure", || run_step(&mut test, "compare test"))
        })();
        t.time("cleanup", || drop(cluster));
        run
    })();

    let after = home_kc.as_deref().map(Fingerprint::of).transpose()?;
    if before != after {
        return Err(format!(
            "~/.kube/config CHANGED during the benchmark: before {before:?}, after {after:?}"
        ));
    }
    result?;
    annotate_results(&out, co, before.as_ref(), after.as_ref())?;
    Ok(out)
}

fn kwokctl_version() -> Option<String> {
    let out = Command::new("kwokctl").arg("--version").output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Entry point for `cargo xtask bench <args>`.
pub fn run(args: &[String]) -> ExitCode {
    if args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "-h" || a == "--help")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--compare")
    {
        let co = match parse_compare_args(args) {
            Ok(co) => co,
            Err(e) => {
                eprintln!("xtask bench: {e}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        };
        install_ctrlc();
        let mut t = Timings::default();
        let res = execute_compare(&co, &mut t);
        eprintln!("\nxtask bench --compare timings:\n{}", t.render());
        return match res {
            Ok(out) => {
                eprintln!("xtask bench: done; results in {}", out.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("xtask bench: FAILED: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if args.iter().any(|a| a == "--fake") {
        return match fake_test(args) {
            Ok((test, pods)) => match execute_fake(test, &pods) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("xtask bench: FAILED: {e}");
                    ExitCode::FAILURE
                }
            },
            Err(e) => {
                eprintln!("xtask bench: {e}\n\n{USAGE}");
                ExitCode::from(2)
            }
        };
    }
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("xtask bench: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    install_ctrlc();
    let mut t = Timings::default();
    let res = execute(&o, &mut t);
    eprintln!("\nxtask bench timings:\n{}", t.render());
    match res {
        Ok(()) => {
            eprintln!("xtask bench: done; results in bench/results.jsonl of the target directory");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("xtask bench: FAILED: {e}");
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
    fn parses_options() {
        let o = parse_args(&args(&[
            "--nodes",
            "5",
            "--pods=100",
            "--keep",
            "--runtime",
            "binary",
            "--",
            "-v",
        ]))
        .unwrap();
        assert_eq!((o.nodes, o.pods, o.keep), (5, 100, true));
        assert_eq!(o.runtime.as_deref(), Some("binary"));
        assert_eq!(o.extra, ["-v"]);
        assert!(parse_args(&args(&["--pods", "0"])).is_err());
        assert!(parse_args(&args(&["--runtime", "x"])).is_err());
    }

    #[test]
    fn parses_fake_options() {
        assert_eq!(parse_fake_args(&args(&["--fake"])).unwrap(), "50000,100000");
        assert_eq!(
            parse_fake_args(&args(&["--fake", "--pods", "20000"])).unwrap(),
            "20000"
        );
        assert!(parse_fake_args(&args(&["--fake", "--pods=10"])).is_err());
        assert!(parse_fake_args(&args(&["--fake", "--nodes=1"])).is_err());
        let test = |a: &[&str]| fake_test(&args(a)).map(|(t, _)| t);
        assert_eq!(test(&["--fake"]), Ok("scale_report"));
        assert_eq!(test(&["--fake", "--guard"]), Ok("regression_budgets"));
        assert!(test(&["--fake", "--guard", "--pods=20000"]).is_err());
    }

    #[test]
    fn batches_cover_everything_once() {
        assert_eq!(batches(5, 2), vec![0..2, 2..4, 4..5]);
        assert_eq!(batches(0, 10), Vec::<std::ops::Range<usize>>::new());
        let total: usize = batches(50_000, 1000)
            .iter()
            .map(ExactSizeIterator::len)
            .sum();
        assert_eq!(total, 50_000);
    }

    #[test]
    fn pods_spread_over_nodes_and_namespaces() {
        let p = pod_manifest(13, 4);
        assert_eq!(p["spec"]["nodeName"], "kwok-node-1");
        assert_eq!(p["metadata"]["namespace"], "bench-3");
        assert_eq!(
            node_manifest(2)["metadata"]["annotations"]["kwok.x-k8s.io/node"],
            "fake"
        );
        let l = list_of(0..3, |i| pod_manifest(i, 2));
        assert_eq!(l["items"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn kwok_args() {
        let o = Opts {
            runtime: Some("podman".into()),
            ..Opts::default()
        };
        let a = kwok_create_args(&o, Path::new("/kc"));
        assert!(a.windows(2).any(|w| w == ["--kubeconfig", "/kc"]));
        assert!(a.windows(2).any(|w| w == ["--runtime", "podman"]));
    }

    #[test]
    fn every_kwokctl_call_names_the_throwaway_kubeconfig() {
        let o = Opts::default();
        let kc = Path::new("/t/bench/kubeconfig");
        for argv in [kwok_create_args(&o, kc), kwok_delete_args(&o.name, kc)] {
            assert!(
                argv.windows(2)
                    .any(|w| w[0] == "--kubeconfig" && w[1] == "/t/bench/kubeconfig"),
                "{argv:?}"
            );
            assert!(argv.windows(2).any(|w| w == ["--name", "k9rs-bench"]));
        }
        // kwokctl is only ever run with these argument lists.
        let src = include_str!("bench.rs");
        let calls = src
            .matches(concat!("Command::new(", "\"kwokctl\")"))
            .count();
        let with_args = [
            concat!("Command::new(", "\"kwokctl\").args(&args)"),
            concat!("Command::new(", "\"kwokctl\").arg(\"--version\")"),
        ]
        .iter()
        .map(|c| src.matches(c).count())
        .sum::<usize>();
        assert_eq!(
            calls, with_args,
            "a kwokctl call without the argument helpers"
        );
    }

    #[test]
    fn parses_compare_options() {
        let co = parse_compare_args(&args(&["--compare"])).unwrap();
        assert_eq!((co.kwok.pods, co.runs, co.statefulsets), (1500, 10, 5));
        assert_eq!(co.kwok.name, "k9rs-compare");
        assert_eq!(co.tools, ["k9s", "k9rs", "sofka"]);
        let co = parse_compare_args(&args(&[
            "--compare",
            "--pods",
            "10000",
            "--runs=3",
            "--tools",
            "k9rs,sofka",
            "--keep",
            "--sofka",
            "/x/sofka",
            "--",
            "-q",
        ]))
        .unwrap();
        assert_eq!((co.kwok.pods, co.runs, co.kwok.keep), (10000, 3, true));
        assert_eq!(co.tools, ["k9rs", "sofka"]);
        assert_eq!(co.sofka.as_deref(), Some(Path::new("/x/sofka")));
        assert_eq!(co.kwok.extra, ["-q"]);
        assert!(parse_compare_args(&args(&["--compare", "--tools", "kubectl"])).is_err());
        assert!(parse_compare_args(&args(&["--compare", "--runs", "0"])).is_err());
        assert!(parse_compare_args(&args(&["--compare", "--bogus"])).is_err());
    }

    #[test]
    fn statefulsets_are_spread_and_replicated() {
        let s = statefulset_manifest(3);
        assert_eq!(s["metadata"]["namespace"], "bench-3");
        assert_eq!(s["spec"]["replicas"], 2);
        assert_eq!(
            s["spec"]["selector"]["matchLabels"],
            s["spec"]["template"]["metadata"]["labels"]
        );
    }

    #[test]
    fn fingerprints_see_changes() {
        let dir = std::env::temp_dir().join(format!("xtask-fp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("config");
        let missing = Fingerprint::of(&f).unwrap();
        assert_eq!(missing.sha256, None);
        std::fs::write(&f, "a").unwrap();
        let a = Fingerprint::of(&f).unwrap();
        std::fs::write(&f, "b").unwrap();
        let b = Fingerprint::of(&f).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_ne!(a, b);
        assert_eq!(
            a.sha256.as_deref(),
            Some("ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb")
        );
    }
}
