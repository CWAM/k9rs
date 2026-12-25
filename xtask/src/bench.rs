//! `cargo xtask bench`: scale benchmark against a KWOK cluster (fake nodes and pods).
//!
//! Creates `kwokctl` cluster `k9rs-bench` (kubeconfig in `target/bench/kubeconfig`), applies
//! N nodes and M pods in batches, runs `crates/k9rs-e2e/tests/it/bench.rs` in release mode and
//! appends one JSON line to `target/bench/results.jsonl`.
//!
//! Less polished than `e2e`: `kwokctl delete cluster` is invoked without `--kubeconfig`, so it
//! may also try to prune the context from your default kubeconfig (harmless if absent).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use serde_json::{Value, json};

use crate::e2e::{
    Timings, flag_value, install_ctrlc, missing_tools, on_path, run_step, valid_cluster_name,
    workspace_root,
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
  exceeded.";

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
    let mut o = Opts::default();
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

fn populate(o: &Opts, kc: &Path) -> Result<(), String> {
    let namespaces = json!({"apiVersion": "v1", "kind": "List", "items":
        (0..NAMESPACES).map(|i| json!({"apiVersion": "v1", "kind": "Namespace",
            "metadata": {"name": format!("bench-{i}")}})).collect::<Vec<_>>()});
    create_from_stdin(kc, &namespaces, "create namespaces")?;
    create_from_stdin(kc, &list_of(0..o.nodes, node_manifest), "create nodes")?;
    for r in batches(o.pods, o.batch) {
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
    let missing = missing_tools(&on_path, &["kwokctl", "kubectl"], std::env::consts::OS);
    if !missing.is_empty() {
        return Err(missing
            .iter()
            .map(|m| format!("missing `{}`: {}", m.tool, m.hint))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let root = workspace_root();
    let dir: PathBuf = root.join("target").join("bench");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let kc = dir.join("kubeconfig");

    t.time("create cluster", || {
        run_step(
            Command::new("kwokctl").args(kwok_create_args(o, &kc)),
            "kwokctl create cluster",
        )
    })?;
    let result = (|| {
        t.time("populate", || populate(o, &kc))?;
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
    if !o.keep {
        eprintln!("==> kwokctl delete cluster --name {}", o.name);
        let _ = run_step(
            Command::new("kwokctl").args(["delete", "cluster", "--name", &o.name]),
            "kwokctl delete",
        );
    }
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
            eprintln!("xtask bench: done; results in target/bench/results.jsonl");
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
}
