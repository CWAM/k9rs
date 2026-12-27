//! `s` against a mocked API server with a fake `kubectl`: the legacy argument
//! vector, the fallback when exec over WebSocket is refused, and the guards.
#![allow(clippy::pedantic)]

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use k9rs::actions::{ActionService, Runtime, ViewCtx};
use k9rs::shell::{ExecEnv, ExecSettings, Kubectl};
use k9rs_core::{Action, Gvr, Key, KeyCode, ObjectKey};
use k9rs_kube::{AccessCache, Discovery};
use k9rs_resources::Registry;
use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client};
use k9rs_tui::Selection;
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;

/// `(argv, env)` of one `kubectl` run.
type Run = (Vec<String>, Vec<(String, String)>);

#[derive(Default)]
struct Fake {
    runs: Mutex<Vec<Run>>,
}

impl Kubectl for Fake {
    fn available(&self) -> bool {
        true
    }
    fn run(&self, argv: &[String], env: &[(String, String)]) -> io::Result<Option<i32>> {
        self.runs
            .lock()
            .unwrap()
            .push((argv.to_vec(), env.to_vec()));
        Ok(Some(0))
    }
}

struct Outcome {
    flashes: Vec<String>,
    runs: Vec<Run>,
    exec_requests: usize,
}

/// Press `s` on pod `default/web` until a flash containing `until` shows up.
async fn press_s(legacy: bool, read_only: bool, allow: bool, until: &str) -> Outcome {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, move |req| match req.path.as_str() {
        "/api/v1/namespaces/default/pods/web" => Reply::ok(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "web", "namespace": "default"},
            "spec": {"containers": [{"name": "main", "image": "x"}]},
            "status": {"phase": "Running"},
        })),
        "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews" => Reply::Json(
            201,
            json!({"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview",
                   "spec": {}, "status": {"allowed": allow}}),
        ),
        "/api" => Reply::ok(json!({"kind": "APIVersions", "versions": []})),
        "/apis" => Reply::ok(json!({"kind": "APIGroupList", "groups": []})),
        // A server (or proxy) that cannot upgrade to WebSocket.
        _ => Reply::Json(400, json!("upgrade not supported")),
    });
    let fake = Arc::new(Fake::default());
    let settings = ExecSettings {
        legacy_exec: legacy,
        kubectl: fake.clone(),
        ..ExecSettings::default()
    };
    let descriptor = Registry::builtin().get(&Gvr::pods()).unwrap().clone();
    let ctx = ViewCtx {
        peers: Arc::from([]),
        view_gvr: Gvr::new("k9rs.view", "1", "pods"),
        gvr: Gvr::pods(),
        descriptor: Some(Arc::new(descriptor)),
        scope_ns: Some("default".into()),
        store: Arc::default(),
        // Built from the mock: nothing here asks for it.
        discovery: Arc::new(Discovery::fetch(&client).await.expect("discovery")),
        access: Arc::new(AccessCache::new(client.clone())),
        client,
        read_only,
        singular: "pod".into(),
        short_names: vec!["po".into()],
        cluster: k9rs_plugin::ClusterInfo {
            context: Some("prod".into()),
            cluster: Some("c".into()),
            user: None,
            groups: None,
            kubeconfig: Some("/tmp/kc".into()),
        },
        plain: true,
        pod: None,
        exec: ExecEnv {
            settings: Arc::new(settings),
            config_dir: None,
            forwards: None,
        },
    };
    let (ui, _ui_rx) = unbounded_channel();
    let (actions, mut rx) = unbounded_channel();
    let service = ActionService::new(ui, actions, Runtime::default());
    let selection = Selection {
        // Rows are keyed by their view.
        key: Some(ObjectKey::new(
            Gvr::new("k9rs.view", "1", "pods"),
            Some("default".into()),
            "web",
        )),
        ..Selection::default()
    };
    service.on_key(
        ctx,
        k9rs::keys::Press::plain(Key::new(KeyCode::Char('s'))),
        selection,
    );
    let mut flashes = Vec::new();
    while !flashes.iter().any(|f: &String| f.contains(until)) {
        let next = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
        match next {
            Ok(Some(Action::Status(s) | Action::Error(s))) => flashes.push(s),
            Ok(Some(_)) => {}
            _ => panic!("no flash containing {until:?}; got {flashes:?}"),
        }
    }
    let runs = fake.runs.lock().unwrap().clone();
    Outcome {
        flashes,
        runs,
        exec_requests: server.count_path("/api/v1/namespaces/default/pods/web/exec"),
    }
}

fn expected() -> Vec<&'static str> {
    vec![
        "kubectl",
        "--context",
        "prod",
        "--kubeconfig",
        "/tmp/kc",
        "exec",
        "-it",
        "-n",
        "default",
        "web",
        "-c",
        "main",
        "--",
        "sh",
        "-c",
        "command -v bash >/dev/null && exec bash || exec sh",
    ]
}

#[tokio::test]
async fn legacy_exec_builds_the_kubectl_argv_without_trying_websocket() {
    let got = press_s(true, false, true, "exited").await;
    assert_eq!(got.runs.len(), 1);
    assert_eq!(got.runs[0].0, expected());
    assert!(got.runs[0].1.is_empty(), "{:?}", got.runs[0].1);
    assert_eq!(got.exec_requests, 0);
}

#[tokio::test]
async fn a_refused_upgrade_falls_back_to_kubectl_and_says_so() {
    let got = press_s(false, false, true, "exited").await;
    assert_eq!(got.exec_requests, 1);
    assert_eq!(got.runs[0].0, expected());
    assert!(
        got.flashes.iter().any(|f| f.contains("using kubectl")),
        "{:?}",
        got.flashes
    );
}

#[tokio::test]
async fn read_only_and_rbac_keep_the_shell_closed() {
    let got = press_s(true, true, true, "read-only").await;
    assert!(got.runs.is_empty(), "{:?}", got.runs);
    let got = press_s(true, false, false, "cannot").await;
    assert!(got.runs.is_empty(), "{:?}", got.flashes);
}
