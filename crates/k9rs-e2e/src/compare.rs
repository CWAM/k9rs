//! The pure parts of the three-way benchmark of k9s, k9rs and sofka
//! (`cargo xtask bench --compare`, driven by `tests/it/compare.rs`): command
//! lines, the isolated environment, reading the resource title off the screen,
//! the order of the runs and the statistics.
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>, scripts/benchmark-k9s.py
//! @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević. The method
//! (a 180×50 terminal, a cleared environment with fresh XDG directories, runs in
//! alternating order, "ready" once the title counts 95 % of the pods and 20 status
//! rows are drawn, RSS sampled 5 s later, the filter and `:statefulsets` steps,
//! median/min/max/p95) is sofka's; this code is written anew for k9rs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Terminal height every program gets.
pub const ROWS: u16 = 50;
/// Terminal width every program gets.
pub const COLS: u16 = 180;
/// Share of the pods the title must count before a program is "ready".
pub const READY_SHARE: f64 = 0.95;
/// Status rows that must be on screen before a program is "ready".
pub const READY_ROWS: usize = 20;
/// Words that make a line a pod row for the readiness rule.
pub const STATUS_WORDS: &[&str] = &["Running", "Succeeded", "Completed", "Pending"];

/// A program under test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tool {
    /// k9s (Go).
    K9s,
    /// This project.
    K9rs,
    /// sofka (Rust).
    Sofka,
}

impl Tool {
    /// Every tool, in the default order.
    pub const ALL: [Self; 3] = [Self::K9s, Self::K9rs, Self::Sofka];

    /// The name used on the command line and in the results.
    pub fn name(self) -> &'static str {
        match self {
            Self::K9s => "k9s",
            Self::K9rs => "k9rs",
            Self::Sofka => "sofka",
        }
    }

    /// The tool called `name`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name.trim())
    }

    /// Arguments of the TUI run: read-only, all namespaces, the pods view, the
    /// given kubeconfig and context. `k9s_extra` is added for k9s only (see
    /// [`k9s_extra_flags`]).
    pub fn tui_args(self, kubeconfig: &Path, context: &str, k9s_extra: &[&str]) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec![
            "--kubeconfig".into(),
            kubeconfig.into(),
            "--context".into(),
            context.into(),
            "--readonly".into(),
            "-A".into(),
        ];
        match self {
            Self::K9s => {
                a.extend(["-c".into(), "pods".into()]);
                a.extend(k9s_extra.iter().map(OsString::from));
            }
            Self::K9rs => a.extend(["-c".into(), "pods".into(), "--no-import".into()]),
            Self::Sofka => a.push("pods".into()),
        }
        a
    }

    /// Flags of [`Self::tui_args`] that the tool's `--help` must list.
    pub fn required_flags(self) -> &'static [&'static str] {
        match self {
            Self::K9s => &["--kubeconfig", "--context", "--readonly", "-A", "-c"],
            Self::K9rs => &[
                "--kubeconfig",
                "--context",
                "--readonly",
                "-A",
                "-c",
                "--no-import",
            ],
            Self::Sofka => &[
                "--kubeconfig",
                "--context",
                "--readonly",
                "-A",
                "[RESOURCE]",
            ],
        }
    }

    /// Arguments that print the version.
    pub fn version_args(self) -> &'static [&'static str] {
        match self {
            Self::K9s => &["version", "--short"],
            Self::K9rs | Self::Sofka => &["--version"],
        }
    }

    /// Arguments that print the help.
    pub fn help_args(self) -> &'static [&'static str] {
        &["--help"]
    }

    /// The object count in the frame title of the `resource` view on `screen`:
    /// `Pods(all)[1,441]` for k9s, `pods[1441]` (`pods(bench-3)[144]` in one
    /// namespace) for k9rs and `pods [1,441]` for sofka. Case and thousands separators are ignored. `None` when no such
    /// title is on screen.
    pub fn title_count(self, screen: &str, resource: &str) -> Option<u64> {
        let text = screen.to_ascii_lowercase();
        let resource = resource.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = text[from..].find(&resource).map(|i| i + from) {
            from = at + resource.len();
            let word_start = text[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
            if !word_start {
                continue;
            }
            let rest = &text[from..];
            let scope = || {
                rest.strip_prefix('(')
                    .and_then(|r| r.split_once(')'))
                    .map(|(_, r)| r)
            };
            let rest = match self {
                // `(all)`, `(bench-3)`: the scope.
                Self::K9s => scope(),
                // k9rs names the scope only when it is not all namespaces.
                Self::K9rs => scope().or(Some(rest)),
                Self::Sofka => rest
                    .starts_with(char::is_whitespace)
                    .then(|| rest.trim_start()),
            };
            if let Some(n) = rest.and_then(bracketed_count) {
                return Some(n);
            }
        }
        None
    }

    /// The readiness rule: the pods title counts at least `threshold` and at least
    /// [`READY_ROWS`] status rows are on screen.
    pub fn is_ready(self, screen: &str, threshold: u64) -> bool {
        self.title_count(screen, "pods")
            .is_some_and(|n| n >= threshold)
            && status_rows(screen) >= READY_ROWS
    }

    /// The filter step is done: the pods title counts one object and its row,
    /// `name` with the status `Running`, is on screen.
    pub fn is_filtered(self, screen: &str, name: &str) -> bool {
        self.title_count(screen, "pods") == Some(1)
            && screen
                .lines()
                .any(|l| l.contains(name) && has_word(l, "Running"))
    }
}

/// `[1,441]…` → 1441. The digits may carry thousands separators; anything may
/// follow them (sofka shows more after the count when filtered).
fn bracketed_count(s: &str) -> Option<u64> {
    let digits: String = s
        .strip_prefix('[')?
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ',')
        .filter(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// Lines of `screen` with one of [`STATUS_WORDS`] as a whole word.
pub fn status_rows(screen: &str) -> usize {
    screen
        .lines()
        .filter(|l| STATUS_WORDS.iter().any(|w| has_word(l, w)))
        .count()
}

/// Does `line` contain `word` with no letter or digit on either side?
fn has_word(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(i, _)| {
        let before = line[..i].chars().next_back();
        let after = line[i + word.len()..].chars().next();
        before.is_none_or(|c| !c.is_alphanumeric()) && after.is_none_or(|c| !c.is_alphanumeric())
    })
}

/// The pod count the title must reach: [`READY_SHARE`] of `pods`, rounded down.
pub fn ready_threshold(pods: usize) -> u64 {
    let pods = u64::try_from(pods).unwrap_or(u64::MAX);
    pods.saturating_mul(95) / 100
}

/// Is `flag` listed in `help` as a word of its own (`-A,`, `--readonly `)?
pub fn help_lists(help: &str, flag: &str) -> bool {
    help.split(|c: char| c.is_whitespace() || c == ',')
        .any(|w| w == flag)
}

/// The optional k9s flags that skip the splash screen and the logo, where its
/// `--help` lists them.
pub fn k9s_extra_flags(help: &str) -> Vec<&'static str> {
    ["--splashless", "--logoless"]
        .into_iter()
        .filter(|f| help_lists(help, f))
        .collect()
}

/// Required flags of `tool` that `help` does not list.
pub fn missing_flags(tool: Tool, help: &str) -> Vec<&'static str> {
    tool.required_flags()
        .iter()
        .copied()
        .filter(|f| !help_lists(help, f))
        .collect()
}

/// Parse `k9s,k9rs,sofka`.
pub fn parse_tools(list: &str) -> Result<Vec<Tool>, String> {
    let mut tools = Vec::new();
    for name in list.split(',').filter(|s| !s.trim().is_empty()) {
        let tool = Tool::from_name(name).ok_or_else(|| format!("unknown tool `{name}`"))?;
        if !tools.contains(&tool) {
            tools.push(tool);
        }
    }
    if tools.is_empty() {
        return Err("no tools given".into());
    }
    Ok(tools)
}

/// The order of the tools in `round`: rotated by one place each round, so that
/// every tool runs first, in the middle and last equally often.
pub fn round_order(tools: &[Tool], round: usize) -> Vec<Tool> {
    let mut v = tools.to_vec();
    if !v.is_empty() {
        let by = round % v.len();
        v.rotate_left(by);
    }
    v
}

/// The directories of one isolated run, all under one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Isolation {
    /// The root.
    pub root: PathBuf,
}

impl Isolation {
    /// Directories to create before starting the program.
    pub fn dirs(&self) -> Vec<PathBuf> {
        [
            "home",
            "xdg/config",
            "xdg/state",
            "xdg/cache",
            "xdg/data",
            "k9s",
            "k9rs/config",
            "k9rs/state",
            "sofka",
        ]
        .iter()
        .map(|d| self.root.join(d))
        .collect()
    }

    /// The copy of the kubeconfig each run gets.
    pub fn kubeconfig(&self) -> PathBuf {
        self.root.join("kubeconfig")
    }

    /// Where k9s reads `config.yaml` from.
    pub fn k9s_config(&self) -> PathBuf {
        self.root.join("k9s").join("config.yaml")
    }

    /// The whole environment of a measured process. Only `PATH` and `LANG` are
    /// read from `parent` (the environment of the harness); every home, config,
    /// state, cache and data directory and `KUBECONFIG` point under the root.
    pub fn env(&self, parent: impl Fn(&str) -> Option<OsString>) -> Vec<(String, OsString)> {
        let at = |p: &str| self.root.join(p).into_os_string();
        vec![
            (
                "PATH".into(),
                parent("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            ),
            (
                "LANG".into(),
                parent("LANG")
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| "en_US.UTF-8".into()),
            ),
            ("TERM".into(), "xterm-256color".into()),
            ("HOME".into(), at("home")),
            ("XDG_CONFIG_HOME".into(), at("xdg/config")),
            ("XDG_STATE_HOME".into(), at("xdg/state")),
            ("XDG_CACHE_HOME".into(), at("xdg/cache")),
            ("XDG_DATA_HOME".into(), at("xdg/data")),
            ("K9S_CONFIG_DIR".into(), at("k9s")),
            ("K9RS_CONFIG_DIR".into(), at("k9rs/config")),
            ("K9RS_STATE_DIR".into(), at("k9rs/state")),
            ("SOFKA_CONFIG_DIR".into(), at("sofka")),
            ("KUBECONFIG".into(), self.kubeconfig().into_os_string()),
        ]
    }
}

/// The k9s `config.yaml` of every run: no check for a newer release, no splash
/// screen and no logo (the keys of k9s 0.51, under `k9s:` and `k9s.ui:`).
pub const K9S_CONFIG: &str = "\
k9s:
  skipLatestRevCheck: true
  ui:
    splashless: true
    logoless: true
";

/// Pick the pod to filter for from `(name, phase)` pairs: the first running pod
/// whose name is not part of any other pod's name, so that filtering for it
/// leaves exactly one row.
pub fn unique_running_pod(pods: &[(String, String)]) -> Option<&str> {
    pods.iter()
        .filter(|(_, phase)| phase == "Running")
        .map(|(name, _)| name.as_str())
        .find(|name| pods.iter().filter(|(n, _)| n.contains(name)).count() == 1)
}

/// Summary statistics of a sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stats {
    /// Number of values.
    pub n: usize,
    /// Median (the mean of the middle two for an even count).
    pub median: f64,
    /// Smallest value.
    pub min: f64,
    /// Largest value.
    pub max: f64,
    /// 95th percentile, interpolated linearly at rank `(n - 1) × 0.95` (the
    /// usual definition, numpy's default; sofka's reports use the same one).
    pub p95: f64,
}

impl Stats {
    /// The statistics of `values`; `None` when it is empty or holds a NaN.
    pub fn of(values: &[f64]) -> Option<Self> {
        if values.is_empty() || values.iter().any(|v| v.is_nan()) {
            return None;
        }
        let mut v = values.to_vec();
        v.sort_by(f64::total_cmp);
        let n = v.len();
        let median = if n % 2 == 1 {
            v[n / 2]
        } else {
            f64::midpoint(v[n / 2 - 1], v[n / 2])
        };
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "sample sizes are tiny; the rank is non-negative"
        )]
        let p95 = {
            let rank = (n - 1) as f64 * 0.95;
            let lo = rank.floor() as usize;
            let hi = (lo + 1).min(n - 1);
            v[lo] + (v[hi] - v[lo]) * (rank - lo as f64)
        };
        Some(Self {
            n,
            median,
            min: v[0],
            max: v[n - 1],
            p95,
        })
    }

    /// As JSON, rounded to two decimals.
    pub fn to_json(&self) -> serde_json::Value {
        let r = |x: f64| (x * 100.0).round() / 100.0;
        serde_json::json!({
            "n": self.n, "median": r(self.median), "min": r(self.min),
            "max": r(self.max), "p95": r(self.p95),
        })
    }
}

/// The median of `values` (`None` when empty).
pub fn median(values: &[f64]) -> Option<f64> {
    Stats::of(values).map(|s| s.median)
}

/// Parse the CPU time `ps -o time=` prints (`1:02.50`, `1:02:03`, `2-01:02:03`)
/// into seconds.
pub fn parse_ps_time(s: &str) -> Option<f64> {
    let s = s.trim();
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().ok()?, r),
        None => (0.0, s),
    };
    let mut secs = 0.0;
    for part in rest.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days * 86_400.0 + secs)
}

/// Parse `utime + stime` out of `/proc/<pid>/stat`, in clock ticks.
pub fn parse_proc_stat_ticks(stat: &str) -> Option<u64> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace().skip(11);
    let utime: u64 = fields.next()?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime + stime)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Screens captured from k9s 0.51.0, k9rs and sofka 0.44.1 at 180×50 on a
    /// KWOK cluster, cut down to the table's title, column header and rows (the
    /// programs' own headers are left out). The names are the benchmark's.
    const K9S_PODS: &str = include_str!("../tests/fixtures/compare/k9s-pods.txt");
    const K9S_FILTERED: &str = include_str!("../tests/fixtures/compare/k9s-filtered.txt");
    const K9S_STS: &str = include_str!("../tests/fixtures/compare/k9s-statefulsets.txt");
    const K9RS_PODS: &str = include_str!("../tests/fixtures/compare/k9rs-pods.txt");
    const K9RS_FILTERED: &str = include_str!("../tests/fixtures/compare/k9rs-filtered.txt");
    const K9RS_STS: &str = include_str!("../tests/fixtures/compare/k9rs-statefulsets.txt");
    const SOFKA_PODS: &str = include_str!("../tests/fixtures/compare/sofka-pods.txt");
    const SOFKA_FILTERED: &str = include_str!("../tests/fixtures/compare/sofka-filtered.txt");
    const SOFKA_STS: &str = include_str!("../tests/fixtures/compare/sofka-statefulsets.txt");

    #[test]
    fn k9s_titles() {
        let t = Tool::K9s;
        assert_eq!(t.title_count(K9S_PODS, "pods"), Some(62));
        assert_eq!(t.title_count(K9S_FILTERED, "pods"), Some(1));
        assert_eq!(t.title_count(K9S_STS, "statefulsets"), Some(1));
        assert_eq!(
            t.title_count("┌── Pods(all)[1,441] ──┐", "pods"),
            Some(1441)
        );
        assert_eq!(t.title_count(K9S_STS, "pods"), None);
        assert!(t.is_filtered(K9S_FILTERED, "bench-pod-0"));
        assert!(!t.is_filtered(K9S_PODS, "bench-pod-0"));
    }

    #[test]
    fn k9rs_titles() {
        let t = Tool::K9rs;
        assert_eq!(t.title_count(K9RS_PODS, "pods"), Some(62));
        assert_eq!(t.title_count(K9RS_FILTERED, "pods"), Some(1));
        assert_eq!(t.title_count(K9RS_STS, "statefulsets"), Some(1));
        assert_eq!(t.title_count(K9RS_STS, "pods"), None);
        assert!(t.is_filtered(K9RS_FILTERED, "bench-pod-0"));
    }

    #[test]
    fn sofka_titles() {
        let t = Tool::Sofka;
        assert_eq!(t.title_count(SOFKA_PODS, "pods"), Some(62));
        assert_eq!(t.title_count(SOFKA_FILTERED, "pods"), Some(1));
        assert_eq!(t.title_count(SOFKA_STS, "statefulsets"), Some(1));
        assert_eq!(t.title_count("│ pods [1,441] │", "pods"), Some(1441));
        assert_eq!(t.title_count(SOFKA_STS, "pods"), None);
        assert!(t.is_filtered(SOFKA_FILTERED, "bench-pod-0"));
    }

    #[test]
    fn titles_need_the_whole_resource_word_and_a_count() {
        assert_eq!(Tool::K9s.title_count("xpods(all)[3]", "pods"), None);
        assert_eq!(Tool::K9s.title_count("pods(all)", "pods"), None);
        assert_eq!(Tool::Sofka.title_count("pods[3]", "pods"), None);
        assert_eq!(Tool::K9rs.title_count("pods pods(all)[7]", "pods"), Some(7));
        assert_eq!(
            Tool::K9rs.title_count("┌ pods[1441] ─┐", "pods"),
            Some(1441)
        );
        assert_eq!(Tool::K9s.title_count("┌ pods[1441] ─┐", "pods"), None);
    }

    #[test]
    fn readiness_needs_count_and_rows() {
        let rows = (0..20)
            .map(|i| format!("bench-0  bench-pod-{i}  1/1  Running  0"))
            .collect::<Vec<_>>()
            .join("\n");
        let screen = format!("┌ pods(all)[95] ┐\n{rows}");
        assert!(Tool::K9rs.is_ready(&screen, 95));
        assert!(!Tool::K9rs.is_ready(&screen, 96));
        let few = format!("┌ pods(all)[95] ┐\n{}", &rows[..rows.len() / 2]);
        assert_eq!(status_rows(&rows), 20);
        assert!(!Tool::K9rs.is_ready(&few, 95));
        assert_eq!(status_rows("a Running\nb NotRunning\nc Pending)\n"), 2);
        assert!(Tool::K9s.is_ready(K9S_PODS, 58));
        assert!(Tool::Sofka.is_ready(SOFKA_PODS, 58));
        assert!(Tool::K9rs.is_ready(K9RS_PODS, 58));
    }

    #[test]
    fn thresholds_round_down() {
        assert_eq!(ready_threshold(1441), 1368);
        assert_eq!(ready_threshold(1510), 1434);
        assert_eq!(ready_threshold(0), 0);
    }

    #[test]
    fn args_per_tool() {
        let kc = Path::new("/r/kubeconfig");
        let s = |t: Tool, extra: &[&str]| -> Vec<String> {
            t.tui_args(kc, "ctx", extra)
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let k9s = s(Tool::K9s, &["--splashless"]);
        assert!(k9s.ends_with(&["-c".into(), "pods".into(), "--splashless".into()]));
        assert!(s(Tool::K9rs, &["--splashless"]).ends_with(&["--no-import".into()]));
        assert_eq!(s(Tool::Sofka, &[]).last().map(String::as_str), Some("pods"));
        for t in Tool::ALL {
            let a = s(t, &[]);
            assert!(a.windows(2).any(|w| w == ["--kubeconfig", "/r/kubeconfig"]));
            assert!(a.windows(2).any(|w| w == ["--context", "ctx"]));
            assert!(a.contains(&"--readonly".into()) && a.contains(&"-A".into()));
        }
        assert_eq!(Tool::K9s.version_args(), ["version", "--short"]);
        assert_eq!(Tool::Sofka.version_args(), ["--version"]);
    }

    #[test]
    fn flags_are_checked_against_help() {
        let help = "  -A, --all-namespaces   all\n      --splashless   x\n      --readonly\n";
        assert_eq!(k9s_extra_flags(help), ["--splashless"]);
        assert!(help_lists(help, "-A"));
        assert!(!help_lists(help, "--read"));
        assert_eq!(
            missing_flags(Tool::K9s, help),
            ["--kubeconfig", "--context", "-c"]
        );
    }

    #[test]
    fn tools_parse_and_rotate() {
        assert_eq!(
            parse_tools("k9s,sofka,k9s").unwrap(),
            [Tool::K9s, Tool::Sofka]
        );
        assert!(parse_tools("k9s,kubectl").is_err());
        assert!(parse_tools("").is_err());
        let all = Tool::ALL;
        assert_eq!(round_order(&all, 0), all);
        assert_eq!(round_order(&all, 1), [Tool::K9rs, Tool::Sofka, Tool::K9s]);
        assert_eq!(round_order(&all, 2), [Tool::Sofka, Tool::K9s, Tool::K9rs]);
        assert_eq!(round_order(&all, 3), all);
        // Over three rounds every tool is first once.
        let firsts: Vec<Tool> = (0..3).map(|r| round_order(&all, r)[0]).collect();
        assert_eq!(firsts.len(), 3);
        assert!(all.iter().all(|t| firsts.contains(t)));
    }

    #[test]
    fn env_inherits_nothing_but_path_and_lang() {
        let iso = Isolation {
            root: PathBuf::from("/bench/run-1"),
        };
        let parent = |k: &str| -> Option<OsString> {
            match k {
                "PATH" => Some("/usr/bin".into()),
                "LANG" => Some("C.UTF-8".into()),
                "HOME" => Some("/Users/me".into()),
                "KUBECONFIG" => Some("/Users/me/.kube/config".into()),
                _ => Some("/Users/me/leak".into()),
            }
        };
        let env = iso.env(parent);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("PATH"), Some("/usr/bin".into()));
        assert_eq!(get("LANG"), Some("C.UTF-8".into()));
        assert_eq!(get("TERM"), Some("xterm-256color".into()));
        for (k, v) in &env {
            let v = v.to_string_lossy();
            assert!(!v.contains("/Users/me"), "{k}={v} was inherited");
            let isolated =
                k == "HOME" || k.starts_with("XDG_") || k.ends_with("_DIR") || k == "KUBECONFIG";
            if isolated {
                assert!(
                    v.starts_with("/bench/run-1/"),
                    "{k}={v} is outside the root"
                );
            }
        }
        for k in [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "K9S_CONFIG_DIR",
            "K9RS_CONFIG_DIR",
            "K9RS_STATE_DIR",
            "SOFKA_CONFIG_DIR",
            "KUBECONFIG",
        ] {
            assert!(get(k).is_some(), "{k} is not set");
        }
        // Each name once, so no later entry silently wins.
        let mut names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), env.len());
        // Nothing to inherit: still a usable environment.
        let bare = iso.env(|_| None);
        assert!(bare.iter().any(|(k, _)| k == "PATH"));
        assert!(iso.dirs().iter().all(|d| d.starts_with(&iso.root)));
        assert!(K9S_CONFIG.contains("skipLatestRevCheck: true"));
    }

    #[test]
    fn unique_pod_is_not_part_of_another_name() {
        let pods: Vec<(String, String)> = [
            ("bench-pod-1", "Running"),
            ("bench-pod-10", "Running"),
            ("bench-pod-2", "Pending"),
            ("bench-pod-3", "Running"),
        ]
        .iter()
        .map(|(n, p)| ((*n).to_owned(), (*p).to_owned()))
        .collect();
        assert_eq!(unique_running_pod(&pods), Some("bench-pod-10"));
        assert_eq!(unique_running_pod(&pods[..1]), Some("bench-pod-1"));
        assert_eq!(unique_running_pod(&pods[2..3]), None);
    }

    #[test]
    fn statistics() {
        let s = Stats::of(&[5.0, 1.0, 3.0, 2.0, 4.0]).unwrap();
        assert_eq!((s.n, s.median, s.min, s.max), (5, 3.0, 1.0, 5.0));
        // rank 3.8: 4 + 0.8 × (5 - 4)
        assert!((s.p95 - 4.8).abs() < 1e-9);
        let even = Stats::of(&[10.0, 20.0, 30.0, 40.0]).unwrap();
        assert!((even.median - 25.0).abs() < 1e-9);
        // rank 2.85: 30 + 0.85 × 10
        assert!((even.p95 - 38.5).abs() < 1e-9);
        let one = Stats::of(&[7.0]).unwrap();
        assert_eq!(
            (one.median, one.p95, one.min, one.max),
            (7.0, 7.0, 7.0, 7.0)
        );
        assert!(Stats::of(&[]).is_none());
        assert!(Stats::of(&[1.0, f64::NAN]).is_none());
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(s.to_json()["p95"], 4.8);
    }

    #[test]
    fn cpu_time_formats() {
        assert_eq!(parse_ps_time("0:01.50"), Some(1.5));
        assert_eq!(parse_ps_time(" 1:02:03 "), Some(3723.0));
        assert_eq!(parse_ps_time("2-00:00:01"), Some(172_801.0));
        assert_eq!(parse_ps_time("x"), None);
        let stat = "42 (k9 s) S 1 2 3 4 5 6 7 8 9 10 250 50 0 0";
        assert_eq!(parse_proc_stat_ticks(stat), Some(300));
        assert_eq!(parse_proc_stat_ticks("garbage"), None);
    }
}
