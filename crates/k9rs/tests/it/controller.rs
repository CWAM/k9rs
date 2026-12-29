//! App-level test: `AppController` against the fake API server.

#![expect(
    clippy::pedantic,
    reason = "test code: pedantic lints don't fit fixtures and assertions"
)]

use std::time::Duration;

use k9rs::controller::{AppController, ControllerConfig};
use k9rs::msg::{CtlMsg, Intent, UiCmd};
use k9rs_core::{Action, CellValue, Delta, Row, Scope};
use k9rs_kube::{ClusterSession, Kubeconfigs};
use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn pod(name: &str, phase: &str) -> Value {
    json!({"apiVersion":"v1","kind":"Pod",
        "metadata":{"name":name,"namespace":"default","creationTimestamp":"2026-01-01T00:00:00Z",
            "resourceVersion":"5","labels":{"app":"web"},
            "managedFields":[{"manager":"kubectl"}]},
        "spec":{"nodeName":"n1","containers":[{"name":"main","image":"nginx:1"}]},
        "status":{"phase":phase,"containerStatuses":[{"name":"main","ready":true,"restartCount":0,
            "image":"nginx:1","imageID":"x","state":{"running":{"startedAt":"2026-01-01T00:00:00Z"}}}]}})
}

fn discovery() -> Value {
    let res = |plural: &str, kind: &str, ns: bool, short: &[&str]| {
        json!({"resource":plural,"responseKind":{"group":"","version":"v1","kind":kind},
            "scope": if ns {"Namespaced"} else {"Cluster"},"singularResource":kind.to_lowercase(),
            "verbs":["get","list","watch"],"shortNames":short})
    };
    json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},
        "items":[{"versions":[{"version":"v1","freshness":"Current",
            "resources":[res("pods","Pod",true,&["po"]),res("events","Event",true,&["ev"])]}]}]})
}

fn server(handle: k9rs_testkit::fake_api::Handle) -> FakeServer {
    FakeServer::spawn(handle, |req| match (req.path.as_str(), req.is_watch()) {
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
            Reply::list(vec![pod("web-1", "Running"), pod("web-2", "Pending")], "10")
        }
        ("/api/v1/namespaces/default/pods" | "/api/v1/pods", true) => Reply::Hang,
        ("/api/v1/namespaces/default/events", _) => Reply::list(
            vec![
                json!({"type":"Normal","reason":"Scheduled","message":"assigned to n1",
                "source":{"component":"scheduler"},"metadata":{"name":"e1"}}),
            ],
            "1",
        ),
        _ => Reply::not_found(),
    })
}

async fn until<T>(rx: &mut UnboundedReceiver<Action>, mut f: impl FnMut(Action) -> Option<T>) -> T {
    let fut = async {
        loop {
            let a = rx.recv().await.expect("action channel closed");
            if let Some(t) = f(a) {
                return t;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .expect("timed out waiting for action")
}

fn text(row: &Row, i: usize) -> String {
    row.cells[i].display(k9rs_core::Timestamp::now())
}

#[tokio::test]
async fn pods_render_drill_yaml_describe() {
    let (client, handle) = mock_client();
    let _server = server(handle);
    let (ui_tx, mut ui_rx) = unbounded_channel();
    let (act_tx, mut act_rx) = unbounded_channel();
    let mut cfg = ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).unwrap());
    cfg.namespace = Some(k9rs::command::NsArg::Named("default".into()));
    let mut ctl = AppController::new(cfg, ui_tx, act_tx);
    ctl.attach(ClusterSession::from_client(client), false)
        .await
        .unwrap();

    ctl.handle(CtlMsg::Command("po".into())).await;
    let view = loop {
        if let UiCmd::PushTable { gvr, .. } = ui_rx.recv().await.unwrap() {
            break gvr;
        }
    };
    let cols = until(&mut act_rx, |a| match a {
        Action::SetColumns(g, c) if g == view => Some(c),
        _ => None,
    })
    .await;
    let name = cols.iter().position(|c| c.name == "NAME").unwrap();
    let status = cols.iter().position(|c| c.name == "STATUS").unwrap();
    assert!(
        cols.iter().all(|c| c.name != "NAMESPACE"),
        "single namespace view"
    );
    let rows = until(&mut act_rx, |a| match a {
        Action::TableDelta(g, Delta::Reset(rows)) if g == view => Some(rows),
        _ => None,
    })
    .await;
    let mut got: Vec<_> = rows
        .iter()
        .map(|r| (text(r, name), text(r, status)))
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("web-1".into(), "Running".into()),
            ("web-2".into(), "Pending".into())
        ]
    );
    assert!(
        rows.iter().all(|r| *r.key.gvr == view),
        "rows are keyed by the view GVR"
    );
    assert!(matches!(rows[0].cells[name], CellValue::Text(_)));

    // YAML hides managedFields.
    ctl.handle(CtlMsg::Select {
        key: "default/web-1".into(),
        intent: Intent::Yaml,
    })
    .await;
    let (mut detail, mut id) = (None, 0);
    while let Ok(c) = ui_rx.try_recv() {
        match c {
            UiCmd::Tag { id: new, .. } => id = new,
            UiCmd::PushDetail { text, .. } => detail = Some(text),
            _ => {}
        }
    }
    let yaml = detail.expect("detail pushed");
    assert!(
        yaml.contains("name: web-1") && !yaml.contains("managedFields"),
        "{yaml}"
    );
    // `m` toggles them in.
    ctl.handle(CtlMsg::ToggleManaged).await;
    let mut shown = String::new();
    while let Ok(c) = ui_rx.try_recv() {
        if let UiCmd::SetDetailText { text, .. } = c {
            shown = text;
        }
    }
    assert!(shown.contains("managedFields"));
    ctl.handle(CtlMsg::Closed(vec![id])).await;

    // Describe includes events.
    ctl.handle(CtlMsg::Select {
        key: "default/web-1".into(),
        intent: Intent::Describe,
    })
    .await;
    let (mut desc, mut id) = (String::new(), 0);
    while let Ok(c) = ui_rx.try_recv() {
        match c {
            UiCmd::Tag { id: new, .. } => id = new,
            UiCmd::PushDetail { text, .. } => desc = text,
            _ => {}
        }
    }
    assert!(
        desc.contains("Events:") && desc.contains("Scheduled"),
        "{desc}"
    );
    ctl.handle(CtlMsg::Closed(vec![id])).await;

    // Enter on a pod opens its containers.
    ctl.handle(CtlMsg::Select {
        key: "default/web-1".into(),
        intent: Intent::Drill,
    })
    .await;
    let mut cview = None;
    while let Ok(c) = ui_rx.try_recv() {
        if let UiCmd::PushTable { gvr, .. } = c {
            cview = Some(gvr);
        }
    }
    let cview = cview.expect("containers view pushed");
    assert_ne!(cview, view);
    let crows = until(&mut act_rx, |a| match a {
        Action::TableDelta(g, Delta::Reset(rows)) if g == cview => Some(rows),
        _ => None,
    })
    .await;
    assert_eq!(crows.len(), 1);
    assert_eq!(crows[0].key.name, "main");
    let _ = Scope::Cluster;
}

#[tokio::test]
async fn unknown_resource_reports_error_without_panicking() {
    let (client, handle) = mock_client();
    let _server = server(handle);
    let (ui_tx, _ui_rx) = unbounded_channel();
    let (act_tx, mut act_rx) = unbounded_channel();
    let mut ctl = AppController::new(
        ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).unwrap()),
        ui_tx,
        act_tx,
    );
    ctl.attach(ClusterSession::from_client(client), false)
        .await
        .unwrap();
    ctl.handle(CtlMsg::Command("nonesuch".into())).await;
    let msg = until(&mut act_rx, |a| match a {
        Action::Error(e) => Some(e),
        _ => None,
    })
    .await;
    assert!(msg.contains("nonesuch"));
}

fn kubeconfig_with(context: &str) -> String {
    format!(
        "apiVersion: v1\nkind: Config\ncurrent-context: {context}\n\
         clusters: [{{name: c, cluster: {{server: 'http://127.0.0.1:1'}}}}]\n\
         users: [{{name: u, user: {{}}}}]\n\
         contexts: [{{name: {context}, context: {{cluster: c, user: u}}}}]\n"
    )
}

#[tokio::test]
async fn a_changed_kubeconfig_list_is_read_without_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/k9rs");
    std::fs::create_dir_all(&dir).unwrap();
    let (one, two) = (home.path().join("one"), home.path().join("two"));
    std::fs::write(&one, kubeconfig_with("first")).unwrap();
    std::fs::write(&two, kubeconfig_with("second")).unwrap();

    let (client, handle) = mock_client();
    let _server = server(handle);
    let (ui_tx, _ui_rx) = unbounded_channel();
    let (act_tx, mut act_rx) = unbounded_channel();
    let mut cfg = ControllerConfig::new(Kubeconfigs::load(&[&one]).unwrap());
    cfg.kubeconfig_files = vec![one.display().to_string()];
    cfg.config_dir = Some(dir.clone());
    cfg.source = Some(k9rs::controller::ConfigSource {
        env: k9rs_config::Env::new(k9rs_config::Os::Linux, home.path()),
        cli: k9rs_config::CliOverrides::default(),
    });
    let mut ctl = AppController::new(cfg, ui_tx, act_tx);
    ctl.attach(ClusterSession::from_client(client), false)
        .await
        .unwrap();

    std::fs::write(
        dir.join("config.yaml"),
        format!(
            "k9rs:\n  kubeconfigs: ['{}', '{}']\n  metricsIntervalSecs: 30\n",
            one.display(),
            two.display()
        ),
    )
    .unwrap();
    ctl.handle(CtlMsg::ConfigChanged).await;
    until(&mut act_rx, |a| match a {
        Action::Status(s) if s == "kubeconfig changed: contexts updated" => Some(()),
        _ => None,
    })
    .await;
}
