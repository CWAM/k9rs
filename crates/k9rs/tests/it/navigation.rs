//! The UI and the controller together, over a fake API server that can be slow:
//! what the user sees and what keys act on stay the same view.
#![allow(clippy::pedantic)]

use std::time::Duration;

use k9rs::controller::{AppController, ControllerConfig};
use k9rs::msg::CtlMsg;
use k9rs::root::Root;
use k9rs_core::{Action, Key, KeyCode};
use k9rs_kube::{ClusterSession, Kubeconfigs};
use k9rs_testkit::fake_api::{FakeServer, Handle, Reply, mock_client};
use k9rs_tui::{Component, Theme};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

fn pod(name: &str) -> Value {
    json!({"apiVersion":"v1","kind":"Pod",
        "metadata":{"name":name,"namespace":"default","creationTimestamp":"2026-01-01T00:00:00Z",
            "resourceVersion":"5"},
        "spec":{"containers":[{"name":"main","image":"nginx:1"}]},
        "status":{"phase":"Running"}})
}

fn discovery() -> Value {
    let res = |plural: &str, kind: &str| {
        json!({"resource":plural,"responseKind":{"group":"","version":"v1","kind":kind},
            "scope":"Namespaced","singularResource":kind.to_lowercase(),
            "verbs":["get","list","watch"]})
    };
    json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},
        "items":[{"versions":[{"version":"v1","freshness":"Current",
            "resources":[res("pods","Pod"),res("events","Event")]}]}]})
}

/// `events` is how the server answers for the events of a description.
fn server(handle: Handle, events: Reply) -> FakeServer {
    FakeServer::spawn(handle, move |req| {
        match (req.path.as_str(), req.is_watch()) {
            ("/api", _) => Reply::ok(discovery()),
            ("/apis", _) => Reply::ok(
                json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},"items":[]}),
            ),
            ("/apis/authorization.k8s.io/v1/selfsubjectaccessreviews", _) => Reply::Json(
                201,
                json!({"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview",
                "metadata":{},"spec":{},"status":{"allowed":true}}),
            ),
            ("/api/v1/namespaces/default/pods" | "/api/v1/pods", false) => {
                Reply::list(vec![pod("web-1")], "10")
            }
            ("/api/v1/namespaces/default/pods" | "/api/v1/pods", true) => Reply::Hang,
            ("/api/v1/namespaces/default/events", _) => events.clone(),
            _ => Reply::not_found(),
        }
    })
}

struct App {
    root: Root,
    ctl: UnboundedSender<CtlMsg>,
    actions: UnboundedReceiver<Action>,
    _server: FakeServer,
}

impl App {
    async fn start(events: Reply) -> Self {
        let (client, handle) = mock_client();
        let server = server(handle, events);
        let (ui_tx, ui_rx) = unbounded_channel();
        let (act_tx, actions) = unbounded_channel();
        let (ctl, ctl_rx) = unbounded_channel();
        let mut cfg = ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).unwrap());
        cfg.namespace = Some(k9rs::command::NsArg::Named("default".into()));
        let mut controller = AppController::new(cfg, ui_tx, act_tx);
        controller
            .attach(ClusterSession::from_client(client), false)
            .await
            .unwrap();
        tokio::spawn(controller.run(ctl_rx));
        let root = Root::new(ctl.clone(), ui_rx, Theme::default(), false);
        let mut app = Self {
            root,
            ctl,
            actions,
            _server: server,
        };
        app.ctl.send(CtlMsg::Command("pods".into())).unwrap();
        app.until("web-1").await;
        app
    }

    fn screen(&mut self) -> String {
        k9rs_testkit::render_to_string(120, 30, |f| self.root.draw(f, f.area()))
    }

    /// Feed the UI what the controller sends for `time`.
    async fn run_for(&mut self, time: Duration) {
        let end = tokio::time::Instant::now() + time;
        while let Ok(Some(a)) = tokio::time::timeout_at(end, self.actions.recv()).await {
            self.root.handle_action(&a);
        }
    }

    async fn until(&mut self, text: &str) {
        for _ in 0..200 {
            if self.screen().contains(text) {
                return;
            }
            self.run_for(Duration::from_millis(20)).await;
        }
        panic!("no {text:?} on screen:\n{}", self.screen());
    }

    fn press(&mut self, code: KeyCode) {
        self.root.handle_action(&Action::Key(Key::new(code)));
    }

    fn type_command(&mut self, line: &str) {
        self.press(KeyCode::Char(':'));
        line.chars().for_each(|c| self.press(KeyCode::Char(c)));
        self.press(KeyCode::Enter);
    }
}

#[tokio::test]
async fn esc_while_a_description_is_read_forgets_it() {
    let slow = Reply::Delayed(
        Duration::from_millis(300),
        Box::new(Reply::list(Vec::new(), "1")),
    );
    let mut app = App::start(slow).await;
    app.press(KeyCode::Enter);
    app.until("containers(web-1)").await;
    app.press(KeyCode::Char('d'));
    app.press(KeyCode::Esc);
    app.run_for(Duration::from_millis(600)).await;
    let screen = app.screen();
    assert_eq!(app.root.depth(), 1, "{screen}");
    assert!(!screen.contains("describe default"), "{screen}");
    // Both sides are on the pods table: drilling works.
    app.press(KeyCode::Enter);
    app.until("containers(web-1)").await;
}

#[tokio::test]
async fn keys_are_handled_while_the_server_is_slow() {
    let mut app = App::start(Reply::Hang).await;
    app.press(KeyCode::Char('d'));
    app.run_for(Duration::from_millis(50)).await;
    app.type_command("ctx");
    app.until("contexts").await;
}

/// The UI drops data for a table it has not been told to push.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn columns_and_rows_never_arrive_before_their_table() {
    let (client, handle) = mock_client();
    let _server = server(handle, Reply::not_found());
    let (ui_tx, mut ui_rx) = unbounded_channel();
    let (act_tx, mut actions) = unbounded_channel();
    let (ctl, ctl_rx) = unbounded_channel();
    let mut cfg = ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).unwrap());
    cfg.namespace = Some(k9rs::command::NsArg::Named("default".into()));
    let mut controller = AppController::new(cfg, ui_tx, act_tx);
    controller
        .attach(ClusterSession::from_client(client), false)
        .await
        .unwrap();
    tokio::spawn(controller.run(ctl_rx));
    let mut pushed = std::collections::HashSet::new();
    // From the second time on the watch is warm: rows follow at once.
    for _ in 0..300 {
        ctl.send(CtlMsg::Command("pods".into())).unwrap();
        loop {
            let action = tokio::time::timeout(Duration::from_secs(10), actions.recv());
            let (table, reset) = match action.await.expect("rows in time").unwrap() {
                Action::SetColumns(g, _) => (g, false),
                Action::TableDelta(g, k9rs_core::Delta::Reset(_)) => (g, true),
                _ => continue,
            };
            while let Ok(cmd) = ui_rx.try_recv() {
                if let k9rs::msg::UiCmd::PushTable { gvr, .. } = cmd {
                    pushed.insert(gvr);
                }
            }
            assert!(pushed.contains(&table), "data before the table {table}");
            if reset {
                break;
            }
        }
    }
}

#[tokio::test]
async fn a_hot_key_to_a_comparison_without_history_closes_the_views_first() {
    let mut app = App::start(Reply::list(Vec::new(), "1")).await;
    app.press(KeyCode::Enter);
    app.until("containers(web-1)").await;
    app.ctl
        .send(CtlMsg::Hotkey {
            command: "diff pod/web-1 default other".into(),
            keep_history: false,
        })
        .unwrap();
    app.run_for(Duration::from_millis(400)).await;
    let screen = app.screen();
    assert_eq!(app.root.depth(), 1, "{screen}");
    assert!(!screen.contains("containers"), "{screen}");
}
