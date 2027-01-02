//! Three-way benchmark of k9s, k9rs and sofka (`cargo xtask bench --compare`).
//!
//! `kwok` measures the programs on a KWOK cluster and is skipped unless
//! `K9RS_COMPARE_KUBECONFIG` is set; `fake_smoke` runs the same driver once
//! against the fake API server (k9rs, plus k9s when it is on `PATH`). The method
//! and its limits are in `docs/benchmark.md`.
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>, scripts/benchmark-k9s.py
//! @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević. Written
//! anew; the pure parts are in `k9rs_e2e::compare`.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use k9rs_e2e::compare::{
    COLS, Isolation, K9S_CONFIG, ROWS, Stats, Tool, k9s_extra_flags, median, missing_flags,
    parse_tools, ready_threshold, round_order, unique_running_pod,
};
use k9rs_e2e::pty::{Term, TermOptions, k9rs_binary};
use k9rs_e2e::{cpu_secs_of, kubeconfig_path, rss_kib_of, sha256_file};
use k9rs_fakeapi::{CONTEXT, FakeApi, Options};
use serde_json::{Value, json};

/// The whole environment of a process.
type Env = Vec<(String, std::ffi::OsString)>;

/// Everything one benchmark needs to know.
struct Plan {
    kubeconfig: PathBuf,
    context: String,
    tools: Vec<(Tool, PathBuf)>,
    /// Pods when the benchmark started; the readiness threshold is 95 % of it.
    pods: usize,
    statefulsets: usize,
    /// The pod filtered for. Not written to the results.
    pod_name: String,
    rounds: usize,
    warmup: usize,
    /// Wait between "ready" and the first RSS sample.
    settle: Duration,
    samples: usize,
    sample_gap: Duration,
    /// Longest wait for one step.
    timeout: Duration,
    command_runs: usize,
    /// Isolated directories of the runs go under it.
    root: PathBuf,
    /// Save the screen after each step into the run's directory.
    dump: bool,
}

/// Poll `term` every millisecond until `done` holds for the screen; the time it
/// took from `start`, or the last screen.
fn poll(
    term: &Term,
    start: Instant,
    timeout: Duration,
    done: impl Fn(&str) -> bool,
) -> Result<f64, String> {
    loop {
        let screen = term.screen();
        if done(&screen) {
            return Ok(start.elapsed().as_secs_f64() * 1000.0);
        }
        if start.elapsed() > timeout {
            return Err(screen);
        }
        if !process_alive(term) {
            return Err(format!("the process exited\n{screen}"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn process_alive(term: &Term) -> bool {
    term.pid().is_some_and(|pid| rss_kib_of(pid).is_some())
}

/// Type `parts`, each its own write, as a terminal sends keys.
fn keys(term: &mut Term, parts: &[&str]) {
    for p in parts {
        term.send(p);
    }
}

/// A fresh isolated directory tree for `name`, with a copy of the kubeconfig
/// and the k9s config.
fn isolate(plan: &Plan, name: &str) -> Isolation {
    let iso = Isolation {
        root: plan.root.join(name),
    };
    let _ = std::fs::remove_dir_all(&iso.root);
    for d in iso.dirs() {
        std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("create {}: {e}", d.display()));
    }
    std::fs::copy(&plan.kubeconfig, iso.kubeconfig()).expect("copy kubeconfig");
    std::fs::write(iso.k9s_config(), K9S_CONFIG).expect("write k9s config");
    iso
}

/// One start of `tool`: every step, or the first that failed.
#[expect(clippy::too_many_lines, reason = "one scenario, read top to bottom")]
fn run_tui(plan: &Plan, tool: Tool, bin: &Path, round: usize, k9s_extra: &[&str]) -> Value {
    let iso = isolate(plan, &format!("{round:02}-{}", tool.name()));
    let env = iso.env(|k| std::env::var_os(k));
    let args = tool.tui_args(&iso.kubeconfig(), &plan.context, k9s_extra);
    let threshold = ready_threshold(plan.pods);
    let opts = TermOptions {
        rows: ROWS,
        cols: COLS,
        answer_queries: true,
    };
    let mut row = serde_json::Map::new();
    row.insert("round".into(), json!(round));
    row.insert("program".into(), json!(tool.name()));
    row.insert("load_before".into(), json!(load_average()));
    let dump = |step: &str, screen: &str| {
        if plan.dump {
            let _ = std::fs::write(iso.root.join(format!("screen-{step}.txt")), screen);
        }
    };

    let start = Instant::now();
    let mut term = Term::spawn_program(bin, &args, &env, opts);
    let pid = term.pid().expect("pid");
    let result = (|| -> Result<(), (String, String)> {
        let fail = |step: &str| {
            let step = step.to_owned();
            move |screen: String| (step, screen)
        };
        let ms = poll(&term, start, plan.timeout, |s| tool.is_ready(s, threshold))
            .map_err(fail("startup"))?;
        let cpu_ready = cpu_secs_of(pid);
        let at_ready = Instant::now();
        row.insert("startup_ms".into(), json!(ms));
        let screen = term.screen();
        let visible = tool.title_count(&screen, "pods");
        row.insert("visible_pods".into(), json!(visible));
        dump("ready", &screen);

        // While waiting for the RSS samples: when does the title count every pod?
        let all = u64::try_from(plan.pods).unwrap_or(u64::MAX);
        let mut all_pods_ms = visible.is_some_and(|n| n >= all).then_some(ms);
        while at_ready.elapsed() < plan.settle {
            if all_pods_ms.is_none()
                && tool
                    .title_count(&term.screen(), "pods")
                    .is_some_and(|n| n >= all)
            {
                all_pods_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(ms) = all_pods_ms {
            row.insert("all_pods_ms".into(), json!(ms));
        }
        let mut rss = Vec::new();
        for i in 0..plan.samples {
            if i > 0 {
                std::thread::sleep(plan.sample_gap);
            }
            if let Some(kib) = rss_kib_of(pid) {
                #[expect(clippy::cast_precision_loss, reason = "KiB of one process")]
                rss.push(kib as f64 / 1024.0);
            }
        }
        row.insert("rss_mib".into(), json!(rss));
        if let (Some(a), Some(b)) = (cpu_ready, cpu_secs_of(pid)) {
            row.insert("cpu_to_ready_s".into(), json!(a));
            let wall = at_ready.elapsed().as_secs_f64();
            row.insert("idle_cpu_pct".into(), json!((b - a) / wall * 100.0));
        }

        // Timed from `/`: a live filter may finish before Enter.
        let start = Instant::now();
        keys(&mut term, &["/", &plan.pod_name, "\r"]);
        let ms = poll(&term, start, plan.timeout, |s| {
            tool.is_filtered(s, &plan.pod_name)
        })
        .map_err(fail("filter"))?;
        row.insert("filter_ms".into(), json!(ms));
        dump("filtered", &term.screen());

        let start = Instant::now();
        keys(&mut term, &["\x1b"]);
        let ms = poll(&term, start, plan.timeout, |s| {
            tool.title_count(s, "pods").is_some_and(|n| n >= threshold)
        })
        .map_err(fail("clear"))?;
        row.insert("clear_ms".into(), json!(ms));

        let start = Instant::now();
        keys(&mut term, &[":", "statefulsets", "\r"]);
        let want = u64::try_from(plan.statefulsets).unwrap_or(u64::MAX);
        let ms = poll(&term, start, plan.timeout, |s| {
            tool.title_count(s, "statefulsets")
                .is_some_and(|n| n >= want)
        })
        .map_err(fail("statefulsets"))?;
        row.insert("statefulsets_ms".into(), json!(ms));
        dump("statefulsets", &term.screen());
        Ok(())
    })();
    if let Err((step, screen)) = result {
        println!(
            "{} round {round}: {step} failed; the screen:\n{screen}",
            tool.name()
        );
        dump(&format!("failed-{step}"), &screen);
        row.insert("error".into(), json!(step));
    }
    drop(term);
    // The next program must not share the machine with this one.
    let gone = Instant::now();
    while rss_kib_of(pid).is_some() && gone.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !plan.dump {
        let _ = std::fs::remove_dir_all(&iso.root);
    }
    Value::Object(row)
}

/// `--version` and `--help` wall times, `plan.command_runs` each after one
/// warm-up, alternating the order of the tools.
fn measure_commands(plan: &Plan) -> BTreeMap<&'static str, BTreeMap<&'static str, Vec<f64>>> {
    let mut out: BTreeMap<&'static str, BTreeMap<&'static str, Vec<f64>>> = BTreeMap::new();
    let tools: Vec<Tool> = plan.tools.iter().map(|(t, _)| *t).collect();
    for (op, args_of) in [
        (
            "version",
            Tool::version_args as fn(Tool) -> &'static [&'static str],
        ),
        ("help", Tool::help_args),
    ] {
        let runs: Vec<(Tool, &PathBuf, Env)> = plan
            .tools
            .iter()
            .map(|(t, bin)| {
                let iso = isolate(plan, &format!("cmd-{}", t.name()));
                (*t, bin, iso.env(|k| std::env::var_os(k)))
            })
            .collect();
        let once = |tool: Tool| -> f64 {
            let (_, bin, env) = runs.iter().find(|(t, _, _)| *t == tool).expect("tool");
            let start = Instant::now();
            let status = Command::new(bin)
                .args(args_of(tool))
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v)))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap_or_else(|e| panic!("run {}: {e}", bin.display()));
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            assert!(status.success(), "{} {op} failed: {status}", tool.name());
            ms
        };
        for t in &tools {
            once(*t);
        }
        for trial in 0..plan.command_runs {
            for t in round_order(&tools, trial) {
                let ms = once(t);
                out.entry(t.name())
                    .or_default()
                    .entry(op)
                    .or_default()
                    .push(ms);
            }
        }
        for t in &tools {
            let _ = std::fs::remove_dir_all(plan.root.join(format!("cmd-{}", t.name())));
        }
    }
    out
}

/// Output of a command, trimmed; `None` when it cannot run or fails.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The 1, 5 and 15 minute load averages.
fn load_average() -> Option<String> {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .or_else(|| {
            output("sysctl", &["-n", "vm.loadavg"]).map(|s| {
                s.trim_matches(|c| c == '{' || c == '}' || c == ' ')
                    .to_owned()
            })
        })
}

/// What the numbers were measured on.
fn machine() -> Value {
    let linux_field = |file: &str, key: &str| {
        std::fs::read_to_string(file).ok().and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(key))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_owned())
        })
    };
    json!({
        "uname": output("uname", &["-a"]),
        "model": output("sysctl", &["-n", "hw.model"]),
        "cpu": output("sysctl", &["-n", "machdep.cpu.brand_string"])
            .or_else(|| linux_field("/proc/cpuinfo", "model name")),
        "cpus": std::thread::available_parallelism().map(usize::from).ok(),
        "memory": output("sysctl", &["-n", "hw.memsize"])
            .and_then(|b| b.parse::<u64>().ok())
            .map(|b| format!("{} MiB", b / (1024 * 1024)))
            .or_else(|| linux_field("/proc/meminfo", "MemTotal")),
        "rustc": output("rustc", &["--version"]),
    })
}

/// Size, hash and version of each binary.
fn binaries(plan: &Plan) -> Value {
    let mut m = serde_json::Map::new();
    for (tool, bin) in &plan.tools {
        let iso = isolate(plan, &format!("version-{}", tool.name()));
        let version = Command::new(bin)
            .args(tool.version_args())
            .env_clear()
            .envs(iso.env(|k| std::env::var_os(k)))
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let _ = std::fs::remove_dir_all(&iso.root);
        m.insert(
            tool.name().into(),
            json!({
                "path": bin,
                "bytes": std::fs::metadata(bin).map(|md| md.len()).ok(),
                "sha256": sha256_file(bin).ok(),
                "version": version,
            }),
        );
    }
    Value::Object(m)
}

/// The `--help` text of `tool`, run in an isolated directory.
fn help_text(plan: &Plan, tool: Tool, bin: &Path) -> String {
    let iso = isolate(plan, &format!("help-{}", tool.name()));
    let out = Command::new(bin)
        .args(tool.help_args())
        .env_clear()
        .envs(iso.env(|k| std::env::var_os(k)))
        .output()
        .unwrap_or_else(|e| panic!("run {} --help: {e}", bin.display()));
    let _ = std::fs::remove_dir_all(&iso.root);
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Median, min, max and p95 per program and measurement.
fn summarize(runs: &[Value], commands: &BTreeMap<&str, BTreeMap<&str, Vec<f64>>>) -> Value {
    let mut out = serde_json::Map::new();
    let programs: Vec<&str> = commands.keys().copied().collect();
    for name in programs {
        let mine: Vec<&Value> = runs.iter().filter(|r| r["program"] == name).collect();
        let mut s = serde_json::Map::new();
        for key in [
            "startup_ms",
            "all_pods_ms",
            "filter_ms",
            "clear_ms",
            "statefulsets_ms",
            "cpu_to_ready_s",
            "idle_cpu_pct",
        ] {
            let v: Vec<f64> = mine.iter().filter_map(|r| r[key].as_f64()).collect();
            if let Some(st) = Stats::of(&v) {
                s.insert(key.into(), st.to_json());
            }
        }
        let rss: Vec<f64> = mine
            .iter()
            .filter_map(|r| {
                let v: Vec<f64> = r["rss_mib"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_f64)
                    .collect();
                median(&v)
            })
            .collect();
        if let Some(st) = Stats::of(&rss) {
            s.insert("rss_mib".into(), st.to_json());
        }
        for (op, samples) in &commands[name] {
            if let Some(st) = Stats::of(samples) {
                s.insert(format!("{op}_ms"), st.to_json());
            }
        }
        s.insert(
            "errors".into(),
            json!(mine.iter().filter(|r| r.get("error").is_some()).count()),
        );
        out.insert(name.into(), Value::Object(s));
    }
    Value::Object(out)
}

/// A markdown table of the medians (with min–max) for the docs.
fn markdown(summary: &Value, tools: &[Tool]) -> String {
    use std::fmt::Write as _;
    let rows = [
        ("startup_ms", "Pods view ready, ms"),
        ("all_pods_ms", "Title counts every pod, ms"),
        ("filter_ms", "Filter for one pod, ms"),
        ("clear_ms", "Clear the filter, ms"),
        ("statefulsets_ms", "`:statefulsets`, ms"),
        ("rss_mib", "RSS 5 s after ready, MiB"),
        ("cpu_to_ready_s", "CPU time until ready, s"),
        ("idle_cpu_pct", "CPU after ready, % of a core"),
        ("version_ms", "Version command, ms"),
        ("help_ms", "Help command, ms"),
    ];
    let mut out = String::from("| Median (min–max) |");
    for t in tools {
        let _ = write!(out, " {} |", t.name());
    }
    out.push_str("\n|---|");
    out.push_str(&"--:|".repeat(tools.len()));
    for (key, label) in rows {
        let _ = write!(out, "\n| {label} |");
        for t in tools {
            let s = &summary[t.name()][key];
            let cell = match (s["median"].as_f64(), s["min"].as_f64(), s["max"].as_f64()) {
                (Some(m), Some(lo), Some(hi)) => format!("{m:.1} ({lo:.1}–{hi:.1})"),
                _ => "—".into(),
            };
            let _ = write!(out, " {cell} |");
        }
    }
    out.push('\n');
    out
}

/// Run the whole plan and return the results document.
fn run(plan: &Plan) -> Value {
    let mut k9s_extra = Vec::new();
    for (tool, bin) in &plan.tools {
        let help = help_text(plan, *tool, bin);
        let missing = missing_flags(*tool, &help);
        assert!(
            missing.is_empty(),
            "{} --help does not list {missing:?}",
            tool.name()
        );
        if *tool == Tool::K9s {
            k9s_extra = k9s_extra_flags(&help);
        }
    }
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let tools: Vec<Tool> = plan.tools.iter().map(|(t, _)| *t).collect();
    let bin = |t: Tool| {
        plan.tools
            .iter()
            .find(|(x, _)| *x == t)
            .map(|(_, b)| b.clone())
            .expect("binary")
    };
    let mut runs = Vec::new();
    let mut warmup = Vec::new();
    for round in 0..plan.warmup + plan.rounds {
        // Round 0 is the warm-up; the measured rounds keep rotating the order.
        for tool in round_order(&tools, round) {
            let row = run_tui(plan, tool, &bin(tool), round, &k9s_extra);
            println!("BENCH-RUN {row}");
            if round < plan.warmup {
                warmup.push(row);
            } else {
                runs.push(row);
            }
        }
    }
    let commands = measure_commands(plan);
    let summary = summarize(&runs, &commands);
    json!({
        "bench": "compare",
        "started_unix": started,
        "machine": machine(),
        "load_after": load_average(),
        "binaries": binaries(plan),
        "k9rs_commit": output("git", &["-C", env!("CARGO_MANIFEST_DIR"), "rev-parse", "HEAD"]),
        "k9rs_dirty": output("git", &["-C", env!("CARGO_MANIFEST_DIR"), "status", "--porcelain"])
            .map(|s| !s.is_empty()),
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "terminal": format!("{COLS}x{ROWS}"),
        "k9s_flags": k9s_extra,
        "pods_before": plan.pods,
        "pod_threshold": ready_threshold(plan.pods),
        "statefulsets_before": plan.statefulsets,
        "rounds": plan.rounds,
        "warmup_rounds": plan.warmup,
        "settle_s": plan.settle.as_secs_f64(),
        "runs": runs,
        "warmup": warmup,
        "commands": commands,
        "summary": summary,
        "markdown": markdown(&summary, &tools),
    })
}

/// `path` to an executable named `name` on `PATH`.
fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn env_or<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// `kubectl --kubeconfig <kc> <args>`, standard output.
fn kubectl(kc: &Path, args: &[&str]) -> String {
    let out = Command::new("kubectl")
        .arg("--kubeconfig")
        .arg(kc)
        .args(args)
        .output()
        .expect("run kubectl");
    assert!(
        out.status.success(),
        "kubectl {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `(name, phase)` of every pod.
fn pods_of(kc: &Path, context: &str) -> Vec<(String, String)> {
    kubectl(
        kc,
        &[
            "--context",
            context,
            "get",
            "pods",
            "-A",
            "--no-headers",
            "-o",
            "custom-columns=N:.metadata.name,P:.status.phase",
        ],
    )
    .lines()
    .filter_map(|l| {
        let mut w = l.split_whitespace();
        Some((w.next()?.to_owned(), w.next()?.to_owned()))
    })
    .collect()
}

/// The benchmark on a cluster, normally a KWOK one set up by `cargo xtask bench --compare`.
#[test]
fn kwok() {
    let Some(kc) = kubeconfig_path("K9RS_COMPARE_KUBECONFIG") else {
        println!("SKIP: K9RS_COMPARE_KUBECONFIG is not set (run `cargo xtask bench --compare`)");
        return;
    };
    let context = std::env::var("K9RS_COMPARE_CONTEXT").expect("K9RS_COMPARE_CONTEXT");
    let tools = parse_tools(
        &std::env::var("K9RS_COMPARE_TOOLS").unwrap_or_else(|_| "k9s,k9rs,sofka".into()),
    )
    .expect("K9RS_COMPARE_TOOLS");
    let tools: Vec<(Tool, PathBuf)> = tools
        .into_iter()
        .map(|t| {
            let bin = match t {
                Tool::K9s => kubeconfig_path("K9RS_COMPARE_K9S").or_else(|| which("k9s")),
                Tool::K9rs => k9rs_binary(),
                Tool::Sofka => kubeconfig_path("K9RS_COMPARE_SOFKA"),
            };
            (t, bin.unwrap_or_else(|| panic!("no {} binary", t.name())))
        })
        .collect();
    let pods = pods_of(&kc, &context);
    let statefulsets = kubectl(
        &kc,
        &[
            "--context",
            &context,
            "get",
            "statefulsets",
            "-A",
            "--no-headers",
        ],
    )
    .lines()
    .count();
    assert!(
        pods.len() >= 22 && statefulsets > 0,
        "needs at least 22 pods and one StatefulSet"
    );
    let pod_name = unique_running_pod(&pods)
        .expect("a running pod with a unique name")
        .to_owned();
    let out = kubeconfig_path("K9RS_COMPARE_OUT").expect("K9RS_COMPARE_OUT");
    let root = out.with_extension("runs");
    let plan = Plan {
        kubeconfig: kc.clone(),
        context: context.clone(),
        tools,
        pods: pods.len(),
        statefulsets,
        pod_name,
        rounds: env_or("K9RS_COMPARE_RUNS", 10),
        warmup: env_or("K9RS_COMPARE_WARMUP", 1),
        settle: Duration::from_secs(5),
        samples: 5,
        sample_gap: Duration::from_millis(250),
        timeout: Duration::from_secs(env_or("K9RS_COMPARE_TIMEOUT", 300)),
        command_runs: env_or("K9RS_COMPARE_COMMAND_RUNS", 100),
        root,
        dump: std::env::var_os("K9RS_COMPARE_DUMP").is_some(),
    };
    let mut result = run(&plan);
    result["pods_after"] = json!(pods_of(&kc, &context).len());
    result["context"] = json!(context);
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).expect("create results dir");
    }
    let text = serde_json::to_string_pretty(&result).expect("json");
    std::fs::write(&out, text + "\n").expect("write results");
    std::fs::write(
        out.with_extension("md"),
        result["markdown"].as_str().unwrap_or_default(),
    )
    .expect("write summary");
    if !plan.dump {
        let _ = std::fs::remove_dir_all(&plan.root);
    }
    println!("{}", result["markdown"].as_str().unwrap_or_default());
    println!("results: {}", out.display());
    let errors: Vec<&Value> = result["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r.get("error").is_some())
        .collect();
    assert!(errors.is_empty(), "runs with errors: {errors:?}");
}

/// The driver end to end against the fake API server: k9rs, and k9s when it is
/// on `PATH` (it is left out otherwise).
#[test]
fn fake_smoke() {
    let Some(k9rs) = k9rs_binary() else { return };
    let api = FakeApi::start_blocking(Options {
        pods: 60,
        ..Options::default()
    })
    .expect("start fake API");
    let dir = tempfile::Builder::new()
        .prefix("k9rs-cmp-")
        .tempdir_in("/tmp")
        .expect("tempdir");
    let kc = dir.path().join("kubeconfig");
    api.write_kubeconfig(&kc).expect("kubeconfig");
    let pods: Vec<(String, String)> = api
        .store()
        .list("", "pods", None)
        .1
        .iter()
        .filter_map(|p| {
            // A pod whose containers are not all ready shows another status than
            // `Running` (such as `CrashLoopBackOff`), so it is no candidate.
            let ready = p
                .pointer("/status/containerStatuses")
                .and_then(Value::as_array)
                .is_some_and(|c| c.iter().all(|c| c["ready"] == true));
            let phase = p.pointer("/status/phase")?.as_str()?;
            Some((
                p.pointer("/metadata/name")?.as_str()?.to_owned(),
                if ready { phase } else { "NotReady" }.to_owned(),
            ))
        })
        .collect();
    let statefulsets = api.store().list("apps", "statefulsets", None).1.len();
    let mut tools = vec![(Tool::K9rs, k9rs)];
    if let Some(k9s) = which("k9s") {
        tools.push((Tool::K9s, k9s));
    }
    let plan = Plan {
        kubeconfig: kc,
        context: CONTEXT.into(),
        tools,
        pods: pods.len(),
        statefulsets,
        pod_name: unique_running_pod(&pods).expect("unique pod").to_owned(),
        rounds: 1,
        warmup: 0,
        settle: Duration::from_millis(100),
        samples: 2,
        sample_gap: Duration::from_millis(50),
        timeout: Duration::from_secs(60),
        command_runs: 2,
        root: dir.path().join("runs"),
        dump: false,
    };
    let result = run(&plan);
    for r in result["runs"].as_array().expect("runs") {
        assert!(r.get("error").is_none(), "{r}");
        for key in ["startup_ms", "filter_ms", "clear_ms", "statefulsets_ms"] {
            assert!(r[key].as_f64().is_some_and(|v| v > 0.0), "{key} in {r}");
        }
        assert!(!r["rss_mib"].as_array().expect("rss").is_empty(), "{r}");
    }
    for (tool, _) in &plan.tools {
        let s = &result["summary"][tool.name()];
        assert_eq!(s["startup_ms"]["n"], 1, "{s}");
        assert_eq!(s["version_ms"]["n"], 2, "{s}");
    }
    assert!(
        result["markdown"]
            .as_str()
            .is_some_and(|m| m.contains("k9rs"))
    );
}
