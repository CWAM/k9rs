//! `--check`, `--snapshot` and `info`: the real binary, no terminal, against
//! the fake API.
//!
//! The probes and the snapshot's shape are ideas from sofka
//! (<https://github.com/nklmilojevic/sofka>, src/main.rs and src/snapshot.rs @ 91ad233),
//! MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use k9rs_e2e::pty::{Session, k9rs_binary};
use k9rs_fakeapi::{FakeApi, Options, kubeconfig_for};
use serde_json::{Value, json};

struct Run {
    code: Option<i32>,
    out: String,
    err: String,
}

/// k9rs on the server at `url` with a fresh home, which must stay empty.
fn headless(url: &str, args: &[&str]) -> Option<Run> {
    let bin = k9rs_binary()?;
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir(&home).expect("home");
    let kubeconfig = dir.path().join("kubeconfig");
    std::fs::write(&kubeconfig, kubeconfig_for(url)).expect("kubeconfig");
    let done = Command::new(bin)
        .arg("--kubeconfig")
        .arg(&kubeconfig)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("K9RS_STATE_DIR", home.join("k9rs-state"))
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::null())
        .output()
        .expect("run k9rs");
    assert_eq!(written(&home), Vec::<String>::new(), "state was written");
    Some(Run {
        code: done.status.code(),
        out: String::from_utf8(done.stdout).expect("utf-8"),
        err: String::from_utf8(done.stderr).expect("utf-8"),
    })
}

fn written(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("read home")
        .map(|e| e.expect("entry").path().display().to_string())
        .collect()
}

fn fake(opts: Options) -> FakeApi {
    FakeApi::start_blocking(opts).expect("start fake API")
}

fn snapshot(api: &FakeApi, command: &str) -> Option<Value> {
    let run = headless(&api.url(), &["--snapshot", "json", "-c", command])?;
    assert_eq!(run.code, Some(0), "{command}: {}", run.err);
    Some(serde_json::from_str(&run.out).expect("json"))
}

/// The cells of column `name`.
fn column(snapshot: &Value, name: &str) -> Vec<String> {
    let columns = snapshot["columns"].as_array().expect("columns");
    let at = columns.iter().position(|c| c == name).expect("column");
    snapshot["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| r[at].as_str().expect("cell").to_owned())
        .collect()
}

#[test]
fn check_reports_a_healthy_cluster() {
    let api = fake(Options::default());
    let Some(run) = headless(&api.url(), &["--check"]) else {
        return;
    };
    assert_eq!(run.code, Some(0), "{}{}", run.out, run.err);
    for line in [
        "connected: yes",
        "context: k9rs-fake",
        "cluster: k9rs-fake",
        &format!("server: {}", api.url()),
        "kubernetes: v1.35.0-k9rs-fake",
        "namespace: default",
        "unread API groups: none",
        "resolve po: v1/pods",
        "resolve deploy: apps/v1/deployments",
        "resolve cm: v1/configmaps",
        "namespaces: 3",
        "watch: ok (pods in default)",
        "status: ok",
    ] {
        assert!(
            run.out.lines().any(|l| l == line),
            "{line:?} in\n{}",
            run.out
        );
    }
    assert!(run.out.contains("kinds: "), "{}", run.out);
    assert!(!run.out.contains('\x1b'), "{}", run.out);
}

#[test]
fn check_fails_fast_without_a_server() {
    let began = Instant::now();
    let Some(run) = headless("http://127.0.0.1:1", &["--check"]) else {
        return;
    };
    assert_eq!(run.code, Some(1), "{}{}", run.out, run.err);
    assert!(run.out.contains("connected: no"), "{}", run.out);
    assert!(began.elapsed() < Duration::from_secs(40));
    let run = headless("http://127.0.0.1:1", &["--snapshot", "text", "-c", "pods"]).expect("run");
    assert_eq!(run.code, Some(1), "{}", run.err);
    assert!(run.out.is_empty(), "{}", run.out);
}

#[test]
fn check_is_degraded_when_pods_cannot_be_watched() {
    let api = fake(Options {
        deny: vec!["list:pods".into(), "watch:pods".into()],
        ..Options::default()
    });
    let Some(run) = headless(&api.url(), &["--check"]) else {
        return;
    };
    assert_eq!(run.code, Some(3), "{}{}", run.out, run.err);
    assert!(
        run.out.contains("watch: failed (pods in default)"),
        "{}",
        run.out
    );
    assert!(run.out.contains("status: degraded (watch)"), "{}", run.out);

    api.set_deny(&["list:namespaces"]);
    let run = headless(&api.url(), &["--check"]).expect("run");
    assert_eq!(run.code, Some(3), "{}", run.out);
    assert!(run.out.contains("namespaces: not permitted"), "{}", run.out);
}

#[test]
fn snapshot_lists_what_the_command_names() {
    let api = fake(Options::default());
    let (_, pods) = api.store().list("", "pods", None);
    let Some(all) = snapshot(&api, "pods -A") else {
        return;
    };
    assert_eq!(all["rows"].as_array().map(Vec::len), Some(pods.len()));
    assert_eq!(all["context"], "k9rs-fake");
    assert_eq!(all["namespace"], "all");
    assert_eq!(all["resource"], "v1/pods");
    assert!(
        all["captured_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    let names = column(&all, "NAME");
    let mut sorted = names.clone();
    sorted.sort_by_key(|n| n.to_lowercase());
    assert_eq!(names, sorted);

    let filtered = snapshot(&api, "po /crash").expect("run");
    assert_eq!(column(&filtered, "NAME"), ["crashloop"]);
    assert_eq!(filtered["filter"], "/crash");

    let selected = snapshot(&api, "widgets -A -l color=red").expect("run");
    assert_eq!(column(&selected, "NAME"), ["cog"]);
    assert_eq!(selected["filter"], "-l color=red");

    // A custom resource: its columns come from its definition.
    let widgets = snapshot(&api, "wg").expect("run");
    assert_eq!(widgets["columns"], json!(["NAME", "AGE"]));
    assert_eq!(column(&widgets, "NAME"), ["sprocket"]);

    // No descriptor: the server's Table.
    let accounts = snapshot(&api, "serviceaccounts").expect("run");
    assert_eq!(column(&accounts, "NAME"), ["default"]);

    // Cluster-scoped.
    let nodes = snapshot(&api, "no").expect("run");
    assert_eq!(nodes["namespace"], "");
    assert!(column(&nodes, "NAME").contains(&"k9rs-worker".to_owned()));
}

#[test]
fn snapshot_rejects_what_is_not_a_table() {
    let api = fake(Options::default());
    let Some(run) = headless(&api.url(), &["--snapshot", "text", "-c", "depolyments"]) else {
        return;
    };
    assert_eq!(run.code, Some(2), "{}", run.err);
    assert!(
        run.err.contains("did you mean \"deployments\""),
        "{}",
        run.err
    );
    for command in ["q", "pods,svc", "helm", "pulses", "/x", "pods -l ="] {
        let run = headless(&api.url(), &["--snapshot", "text", "-c", command]).expect("run");
        assert_eq!(run.code, Some(2), "{command}: {}", run.err);
        assert!(run.out.is_empty(), "{command}: {}", run.out);
    }
}

#[test]
fn snapshot_columns_are_the_table_headers() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy\r");
    let screen = s.term.expect("UP-TO-DATE");
    let header: Vec<&str> = screen
        .lines()
        .find(|l| l.contains("UP-TO-DATE"))
        .expect("header")
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '%'))
        .filter(|w| !w.is_empty())
        .collect();
    let deploy = snapshot(&s.api, "deploy").expect("run");
    assert_eq!(deploy["columns"], json!(header), "{screen}");
}

#[test]
fn no_format_lets_an_escape_sequence_through() {
    let api = fake(Options::default());
    api.store()
        .seed(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "evil\u{1b}[31m", "namespace": "default",
                "labels": {"paint": "\u{1b}[31m"}},
            "spec": {"containers": [{"name": "c", "image": "i\u{9b}31m"}]}}))
        .expect("seed");
    for format in ["text", "json", "yaml"] {
        let Some(run) = headless(&api.url(), &["--snapshot", format, "-c", "pods"]) else {
            return;
        };
        assert_eq!(run.code, Some(0), "{}", run.err);
        assert!(
            run.out.contains("evil<U+001B>[31m"),
            "{format}: {}",
            run.out
        );
        assert!(!run.out.contains(['\u{1b}', '\u{9b}']), "{format}");
    }
}

#[test]
fn info_offline_needs_no_server() {
    let Some(run) = headless("http://127.0.0.1:1", &["info", "--offline"]) else {
        return;
    };
    assert_eq!(run.code, Some(0), "{}", run.err);
    for key in [
        "version: ",
        "commit: ",
        "target: ",
        "features: none",
        "config dir: ",
        "state dir: ",
        "kubeconfig: ",
        "current context: k9rs-fake",
    ] {
        assert!(run.out.contains(key), "{key:?} in\n{}", run.out);
    }
    assert!(!run.out.contains("connected"), "{}", run.out);
}
