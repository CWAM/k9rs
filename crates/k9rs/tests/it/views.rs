//! Logs, secret decoding and the failed-connect header, against the fake API.
#![allow(clippy::pedantic)]

use std::time::Duration;

use k9rs::command::NsArg;
use k9rs::controller::{AppController, ControllerConfig};
use k9rs::logs::{SharedLog, Window};
use k9rs::msg::{CtlMsg, Intent, UiCmd};
use k9rs::root::Root;
use k9rs_core::{Action, Delta};
use k9rs_kube::{ClusterSession, Kubeconfigs};
use k9rs_testkit::fake_api::{FakeServer, RecordedRequest, Reply, mock_client};
use k9rs_tui::{Component, DialogValue, Theme};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn web_pod(name: &str, containers: &[&str]) -> Value {
    let cs: Vec<Value> = containers
        .iter()
        .map(|c| json!({"name": c, "image": "x"}))
        .collect();
    json!({"apiVersion":"v1","kind":"Pod",
        "metadata":{"name":name,"namespace":"default","labels":{"app":"web"}},
        "spec":{"containers":cs},"status":{"phase":"Running"}})
}

fn secret() -> Value {
    json!({"apiVersion":"v1","kind":"Secret","type":"Opaque",
        "metadata":{"name":"db","namespace":"default","annotations":{
            "kubectl.kubernetes.io/last-applied-configuration":
            "{\"apiVersion\":\"v1\",\"kind\":\"Secret\",\"metadata\":{\"name\":\"db\",\"namespace\":\"default\"},\"stringData\":{\"password\":\"hunter2\"}}"}},
        "data":{"password":"aHVudGVyMg=="}})
}

fn discovery() -> Value {
    let res = |plural: &str, kind: &str| {
        json!({"resource":plural,"responseKind":{"group":"","version":"v1","kind":kind},
            "scope":"Namespaced","singularResource":kind.to_lowercase(),
            "verbs":["get","list","watch"],"shortNames":[]})
    };
    json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},
        "items":[{"versions":[{"version":"v1","freshness":"Current",
            "resources":[res("pods","Pod"),res("secrets","Secret")]}]}]})
}

fn reply(req: &RecordedRequest) -> Reply {
    let path = req.path.as_str();
    if path.ends_with("/log") {
        return Reply::text("2026-01-01T00:00:00Z hello from the fake\n");
    }
    match (path, req.is_watch()) {
        ("/api", _) => Reply::ok(discovery()),
        ("/apis", _) => Reply::ok(
            json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},"items":[]}),
        ),
        ("/apis/authorization.k8s.io/v1/selfsubjectaccessreviews", _) => Reply::Json(
            201,
            json!({"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview",
                "metadata":{},"spec":{},"status":{"allowed":true}}),
        ),
        ("/api/v1/namespaces/default/pods" | "/api/v1/pods", false) => Reply::list(
            vec![
                web_pod("web-1", &["main"]),
                web_pod("duo", &["app", "side"]),
            ],
            "10",
        ),
        ("/api/v1/namespaces/default/pods/duo", _) => Reply::ok(web_pod("duo", &["app", "side"])),
        ("/api/v1/namespaces/default/pods/web-1", _) => Reply::ok(web_pod("web-1", &["main"])),
        ("/api/v1/namespaces/default/secrets" | "/api/v1/secrets", false) => {
            Reply::list(vec![secret()], "3")
        }
        ("/api/v1/namespaces/default/secrets/db", _) => Reply::ok(secret()),
        (_, true) => Reply::Hang,
        _ => Reply::not_found(),
    }
}

struct App {
    ctl: AppController,
    ui: UnboundedReceiver<UiCmd>,
    actions: UnboundedReceiver<Action>,
    server: FakeServer,
}

async fn app(resource: &str) -> App {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, reply);
    let (ui_tx, ui) = unbounded_channel();
    let (act_tx, actions) = unbounded_channel();
    let mut cfg = ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).unwrap());
    cfg.namespace = Some(NsArg::Named("default".into()));
    let mut ctl = AppController::new(cfg, ui_tx, act_tx);
    ctl.attach(ClusterSession::from_client(client), false)
        .await
        .unwrap();
    ctl.handle(CtlMsg::Command(resource.into())).await;
    let mut a = App {
        ctl,
        ui,
        actions,
        server,
    };
    a.rows().await;
    a
}

impl App {
    /// Wait until the newest table has its rows (so selection can resolve).
    async fn rows(&mut self) {
        let wait = async {
            loop {
                if let Some(Action::TableDelta(_, Delta::Reset(_))) = self.actions.recv().await {
                    break;
                }
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(5), wait).await;
        assert!(
            waited.is_ok(),
            "no rows; requests: {:#?}",
            self.server.requests()
        );
    }

    async fn select(&mut self, key: &str, intent: Intent) {
        self.ctl
            .handle(CtlMsg::Select {
                key: key.into(),
                intent,
            })
            .await;
    }

    fn ui_cmds(&mut self) -> Vec<UiCmd> {
        std::iter::from_fn(|| self.ui.try_recv().ok()).collect()
    }

    fn pushed_log(&mut self) -> SharedLog {
        self.ui_cmds()
            .into_iter()
            .find_map(|c| match c {
                UiCmd::PushLog(l) => Some(l),
                _ => None,
            })
            .expect("log view pushed")
    }

    /// Answer the container picker with item `i` (0 = all containers).
    async fn pick(&mut self, i: usize) {
        let token = self
            .ui_cmds()
            .into_iter()
            .find_map(|c| match c {
                UiCmd::Dialog { token, .. } => Some(token),
                _ => None,
            })
            .expect("container picker");
        self.ctl
            .handle(CtlMsg::Dialog {
                token,
                value: Some(DialogValue::Picked(i)),
            })
            .await;
    }

    fn log_requests(&self) -> Vec<RecordedRequest> {
        self.server
            .requests()
            .into_iter()
            .filter(|r| r.path.ends_with("/log"))
            .collect()
    }
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn has_line(log: &SharedLog) -> bool {
    log.lock().lines().any(|l| l == "hello from the fake")
}

#[tokio::test]
async fn l_streams_the_pod_log_and_window_keys_restart_it() {
    let mut a = app("pods").await;
    a.select("default/web-1", Intent::Logs).await;
    let log = a.pushed_log();
    eventually("the log line", || has_line(&log)).await;
    let first = a.log_requests().remove(0);
    assert_eq!(first.path, "/api/v1/namespaces/default/pods/web-1/log");
    assert_eq!(first.query_param("follow"), Some("true"));
    assert_eq!(first.query_param("tailLines"), Some("100"));
    assert_eq!(first.query_param("sinceSeconds"), None);
    assert_eq!(first.query_param("previous"), None);
    assert_eq!(first.query_param("container"), None, "single container");

    a.ctl.handle(CtlMsg::LogWindow(Window::Last(300))).await;
    eventually("the windowed request", || {
        a.log_requests()
            .iter()
            .any(|r| r.query_param("sinceSeconds") == Some("300"))
    })
    .await;
    let again = a
        .log_requests()
        .into_iter()
        .find(|r| r.query_param("sinceSeconds") == Some("300"))
        .unwrap();
    assert_eq!(again.query_param("tailLines"), None);
    eventually("the line again", || has_line(&log)).await;
}

#[tokio::test]
async fn multi_container_logs_read_what_was_picked() {
    // (picker item, or the container row to drill to; `p`?; containers read)
    let cases: [(Result<usize, &str>, bool, &[&str]); 3] = [
        (Ok(0), true, &["app", "side"]),
        (Ok(2), false, &["side"]),
        (Err("default/side"), false, &["side"]),
    ];
    for (how, previous, want) in cases {
        let case = format!("{how:?} previous={previous}");
        let intent = if previous {
            Intent::PreviousLogs
        } else {
            Intent::Logs
        };
        let mut a = app("pods").await;
        match how {
            Ok(item) => {
                a.select("default/duo", intent).await;
                assert!(a.log_requests().is_empty(), "{case}: asked before reading");
                a.pick(item).await;
            }
            Err(row) => {
                a.select("default/duo", Intent::Drill).await;
                a.rows().await;
                a.select(row, intent).await;
            }
        }
        let log = a.pushed_log();
        eventually("the requests", || a.log_requests().len() >= want.len()).await;
        eventually("lines", || has_line(&log)).await;
        let mut containers = Vec::new();
        for r in a.log_requests() {
            assert_eq!(r.path, "/api/v1/namespaces/default/pods/duo/log", "{case}");
            assert_eq!(
                r.query_param("previous"),
                previous.then_some("true"),
                "{case}"
            );
            assert_eq!(r.query_param("follow").is_none(), previous, "{case}");
            containers.push(r.query_param("container").unwrap().to_owned());
        }
        containers.sort();
        assert_eq!(containers, want, "{case}");
    }
}

#[tokio::test]
async fn x_decodes_a_secret_and_toggles_back() {
    let mut a = app("secrets").await;
    a.select("default/db", Intent::Decode).await;
    let shown = a
        .ui_cmds()
        .into_iter()
        .find_map(|c| match c {
            UiCmd::PushDetail { title, text } => Some((title, text)),
            _ => None,
        })
        .expect("detail pushed");
    assert_eq!(shown.0, "decoded default/db");
    assert!(shown.1.contains("password: hunter2"), "{}", shown.1);
    assert!(shown.1.starts_with("# values decoded"), "{}", shown.1);

    let mut toggle = async || {
        a.ctl.handle(CtlMsg::ToggleDecode).await;
        a.ui_cmds()
            .into_iter()
            .find_map(|c| match c {
                UiCmd::SetDetailText { text, .. } => Some(text),
                _ => None,
            })
            .expect("text replaced")
    };
    let encoded = toggle().await;
    assert!(encoded.contains("aHVudGVyMg==") && !encoded.contains("hunter2"));
    assert!(toggle().await.contains("hunter2"));
}

/// SEC-2: the annotation `kubectl apply` leaves repeats a Secret's values.
#[tokio::test]
async fn an_applied_secret_shows_no_value_in_yaml_or_diff_until_decoded() {
    let mut a = app("secrets").await;
    a.select("default/db", Intent::Yaml).await;
    let yaml = a
        .ui_cmds()
        .into_iter()
        .find_map(|c| match c {
            UiCmd::PushDetail { text, .. } => Some(text),
            _ => None,
        })
        .expect("detail pushed");
    assert!(!yaml.contains("hunter2"), "{yaml}");
    assert!(yaml.contains("last-applied-configuration hidden"), "{yaml}");

    a.ctl.handle(CtlMsg::ToggleDiff).await;
    let diff = a
        .ui_cmds()
        .into_iter()
        .find_map(|c| match c {
            UiCmd::SetDiff { text, .. } => Some(text),
            _ => None,
        })
        .expect("diff shown");
    assert!(!diff.contains("hunter2"), "{diff}");
    assert!(!diff.contains("aHVudGVyMg=="), "{diff}");

    a.ctl.handle(CtlMsg::ToggleDecode).await;
    let decoded = a
        .ui_cmds()
        .into_iter()
        .filter_map(|c| match c {
            UiCmd::SetDetailText { text, .. } => Some(text),
            _ => None,
        })
        .last()
        .expect("text replaced");
    assert!(decoded.contains("hunter2"), "{decoded}");
    assert!(decoded.contains("last-applied-configuration:"), "{decoded}");
}

#[tokio::test]
async fn failed_connect_keeps_the_attempted_context_in_the_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(
        &path,
        "apiVersion: v1\nkind: Config\ncurrent-context: prod\n\
         clusters:\n- name: eks-prod\n  cluster:\n    server: http://127.0.0.1:1\n\
         users:\n- name: me\n  user: {token: t}\n\
         contexts:\n- name: prod\n  context: {cluster: eks-prod, user: me}\n",
    )
    .unwrap();
    let (ui_tx, ui_rx) = unbounded_channel();
    let (act_tx, mut actions) = unbounded_channel();
    let (ctl_tx, _ctl_rx) = unbounded_channel();
    let cfg = ControllerConfig::new(Kubeconfigs::load(&[path]).unwrap());
    let mut ctl = AppController::new(cfg, ui_tx, act_tx);
    let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
    ctl.handle(CtlMsg::Start).await;
    while let Ok(a) = actions.try_recv() {
        root.handle_action(&a);
    }
    let screen = k9rs_testkit::render_to_string(120, 16, |f| root.draw(f, f.area()));
    assert!(screen.contains("Context: prod"), "{screen}");
    assert!(screen.contains("Cluster: eks-prod"), "{screen}");
    assert!(screen.contains("✖"), "failure badge: {screen}");
}

#[test]
fn settings_read_again_replace_the_old_ones() {
    let mut cfg =
        k9rs::controller::ControllerConfig::new(k9rs_kube::Kubeconfigs::load::<&str>(&[]).unwrap());
    let mut file = k9rs_config::K9rsConfig::default();
    file.k9rs.restore_port_forwards = true;
    file.k9rs.allow_read_only_override = true;
    cfg.apply_config(&file, None);
    assert!(cfg.exec.restore_port_forwards && cfg.allow_read_only_override);
    cfg.apply_config(&k9rs_config::K9rsConfig::default(), None);
    assert!(!cfg.exec.restore_port_forwards && !cfg.allow_read_only_override);
}
