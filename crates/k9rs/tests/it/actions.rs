//! Actions end to end: keys in the real `Root` → `AppController` → dialogs →
//! requests observed on the fake API server. Nothing here talks to a cluster,
//! a terminal or a real plugin process.

#![expect(
    clippy::pedantic,
    reason = "test code: pedantic lints don't fit fixtures and assertions"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::Method;
use k9rs::actions::{InlineSuspend, Runtime};
use k9rs::controller::{AppController, ControllerConfig};
use k9rs::msg::CtlMsg;
use k9rs::plugin_exec::{Captured, Runner};
use k9rs::root::Root;
use k9rs_config::k9s::Plugins;
use k9rs_core::{Action, Key, KeyCode};
use k9rs_fakeapi::FakeApi;
use k9rs_kube::{ClusterSession, Kubeconfigs};
use k9rs_plugin::{CommandSpec, PluginSet};
use k9rs_testkit::fake_api::{FakeServer, RecordedRequest, Reply, mock_client, watch_event};
use k9rs_testkit::render_to_string;
use k9rs_tui::{Component, Theme};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

// ------------------------------------------------------------------ fixtures

fn pod(name: &str) -> Value {
    json!({"apiVersion":"v1","kind":"Pod",
        "metadata":{"name":name,"namespace":"default","creationTimestamp":"2026-01-01T00:00:00Z",
            "resourceVersion":"5","uid":format!("uid-{name}")},
        "spec":{"nodeName":"n1","containers":[{"name":"main","image":"nginx:1"}]},
        "status":{"phase":"Running","containerStatuses":[{"name":"main","ready":true,"restartCount":0,
            "image":"nginx:1","imageID":"x","state":{"running":{"startedAt":"2026-01-01T00:00:00Z"}}}]}})
}

fn deployment() -> Value {
    json!({"apiVersion":"apps/v1","kind":"Deployment",
        "metadata":{"name":"web","namespace":"default","creationTimestamp":"2026-01-01T00:00:00Z",
            "resourceVersion":"7","uid":"u1"},
        "spec":{"replicas":2,"selector":{"matchLabels":{"app":"web"}},
            "template":{"metadata":{"labels":{"app":"web"}},
                "spec":{"containers":[{"name":"main","image":"nginx:1"}]}}},
        "status":{"replicas":2,"readyReplicas":2,"updatedReplicas":2,"availableReplicas":2}})
}

fn node() -> Value {
    json!({"apiVersion":"v1","kind":"Node",
        "metadata":{"name":"n1","creationTimestamp":"2026-01-01T00:00:00Z","resourceVersion":"3"},
        "spec":{},"status":{"conditions":[{"type":"Ready","status":"True"}],
            "nodeInfo":{"kubeletVersion":"v1.30.0"}}})
}

fn volume() -> Value {
    json!({"apiVersion":"v1","kind":"PersistentVolume",
        "metadata":{"name":"data-7","creationTimestamp":"2026-01-01T00:00:00Z","resourceVersion":"4"},
        "spec":{"capacity":{"storage":"1Gi"}},"status":{"phase":"Bound"}})
}

fn discovery_core() -> Value {
    let res = |plural: &str, kind: &str, ns: bool, short: &[&str]| {
        json!({"resource":plural,"responseKind":{"group":"","version":"v1","kind":kind},
            "scope": if ns {"Namespaced"} else {"Cluster"},"singularResource":kind.to_lowercase(),
            "verbs":["get","list","watch","delete","patch"],"shortNames":short})
    };
    json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},
        "items":[{"versions":[{"version":"v1","freshness":"Current","resources":[
            res("pods","Pod",true,&["po"]),
            res("nodes","Node",false,&["no"]),
            res("persistentvolumes","PersistentVolume",false,&["pv"]),
            res("events","Event",true,&["ev"])]}]}]})
}

fn discovery_apis() -> Value {
    json!({"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},
        "items":[{"metadata":{"name":"apps"},"versions":[{"version":"v1","freshness":"Current","resources":[
            {"resource":"deployments","responseKind":{"group":"apps","version":"v1","kind":"Deployment"},
             "scope":"Namespaced","singularResource":"deployment",
             "verbs":["get","list","watch","delete","patch"],"shortNames":["deploy"]}]}]}]})
}

type Deny = Arc<Mutex<Vec<(String, String)>>>;
type Handler = Box<dyn FnMut(&RecordedRequest) -> Option<Reply> + Send>;

fn api(deny: Deny, mut extra: Handler) -> impl FnMut(&RecordedRequest) -> Reply + Send + 'static {
    move |req| {
        if let Some(r) = extra(req) {
            return r;
        }
        match (req.method.clone(), req.path.as_str(), req.is_watch()) {
            (_, "/api", _) => Reply::ok(discovery_core()),
            (_, "/apis", _) => Reply::ok(discovery_apis()),
            (_, "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews", _) => {
                let body = req.json_body().unwrap_or_default();
                let a = &body["spec"]["resourceAttributes"];
                let verb = a["verb"].as_str().unwrap_or_default().to_owned();
                let mut res = a["resource"].as_str().unwrap_or_default().to_owned();
                if let Some(sub) = a["subresource"].as_str() {
                    res = format!("{res}/{sub}");
                }
                let denied = deny
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(v, r)| *v == verb && *r == res);
                let mut out = body;
                out["status"] = json!({"allowed": !denied});
                Reply::Json(201, out)
            }
            (Method::GET, "/api/v1/namespaces/default/pods" | "/api/v1/pods", false) => {
                Reply::list(vec![pod("web-1"), pod("web-2")], "10")
            }
            (
                Method::GET,
                "/apis/apps/v1/namespaces/default/deployments" | "/apis/apps/v1/deployments",
                false,
            ) => Reply::list(vec![deployment()], "10"),
            (Method::GET, "/api/v1/nodes", false) => Reply::list(vec![node()], "10"),
            (Method::GET, "/api/v1/persistentvolumes", false) => Reply::list(vec![volume()], "10"),
            (Method::GET, _, true) => Reply::Hang,
            (Method::DELETE, _, _) => Reply::ok(json!({"kind":"Status","status":"Success"})),
            (Method::PATCH, p, _) if p.ends_with("/scale") => Reply::ok(
                json!({"kind":"Scale","apiVersion":"autoscaling/v1","metadata":{"name":"web"},
                "spec":{"replicas":5}}),
            ),
            (Method::PATCH, ..) => Reply::ok(deployment()),
            _ => Reply::not_found(),
        }
    }
}

struct Harness {
    root: Root,
    ctl: AppController,
    ctl_rx: UnboundedReceiver<CtlMsg>,
    act_rx: UnboundedReceiver<Action>,
    /// The mock server, when the test answers requests itself.
    server: Option<FakeServer>,
    /// The stateful fake API server, when the test runs on it.
    api: Option<FakeApi>,
}

fn no_extra() -> Handler {
    Box::new(|_| None)
}

async fn harness(read_only: bool, deny: &[(&str, &str)], extra: Handler) -> Harness {
    harness_with(deny, extra, |cfg| cfg.state.read_only = read_only).await
}

async fn harness_with(
    deny: &[(&str, &str)],
    extra: Handler,
    set_up: impl FnOnce(&mut ControllerConfig),
) -> Harness {
    let (client, handle) = mock_client();
    let deny: Deny = Arc::new(Mutex::new(
        deny.iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    ));
    let server = FakeServer::spawn(handle, api(deny, extra));
    let mut h = harness_on(client, set_up).await;
    h.server = Some(server);
    h
}

/// A harness whose controller talks to `client`, in namespace `default`.
async fn harness_on(client: kube::Client, set_up: impl FnOnce(&mut ControllerConfig)) -> Harness {
    let (ui_tx, ui_rx) = unbounded_channel();
    let (act_tx, act_rx) = unbounded_channel();
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let mut cfg = ControllerConfig::new(Kubeconfigs::load::<&str>(&[]).unwrap());
    cfg.namespace = Some(k9rs::command::NsArg::Named("default".into()));
    set_up(&mut cfg);
    let mut ctl = AppController::new(cfg, ui_tx, act_tx);
    ctl.attach(ClusterSession::from_client(client), false)
        .await
        .unwrap();
    let root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
    Harness {
        root,
        ctl,
        ctl_rx,
        act_rx,
        server: None,
        api: None,
    }
}

impl Harness {
    /// Deliver everything that is pending in both directions.
    async fn pump(&mut self) {
        loop {
            let mut progress = false;
            while let Ok(a) = self.act_rx.try_recv() {
                self.root.handle_action(&a);
                progress = true;
            }
            while let Ok(m) = self.ctl_rx.try_recv() {
                self.ctl.handle(m).await;
                progress = true;
            }
            if !progress {
                break;
            }
        }
        self.root.handle_action(&Action::Render);
    }

    async fn settle(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        for _ in 0..500 {
            self.pump().await;
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let reqs: Vec<String> = self
            .server
            .as_ref()
            .map(FakeServer::requests)
            .unwrap_or_default()
            .iter()
            .map(|r| format!("{} {}?{}", r.method, r.path, r.query))
            .collect();
        panic!("timed out waiting for {what}\n{}\n{reqs:#?}", self.screen());
    }

    fn screen(&mut self) -> String {
        render_to_string(120, 30, |f| self.root.draw(f, f.area()))
    }

    fn press(&mut self, key: Key) {
        self.root.handle_action(&Action::Key(key));
    }

    fn type_text(&mut self, s: &str) {
        for c in s.chars() {
            self.press(Key::new(KeyCode::Char(c)));
        }
    }

    async fn open(&mut self, cmd: &str, row: &str) {
        self.ctl.handle(CtlMsg::Command(cmd.into())).await;
        let row = row.to_owned();
        self.settle("the table rows", move |h| h.screen().contains(&row))
            .await;
    }

    fn requests(&self, method: Method) -> Vec<RecordedRequest> {
        self.server
            .as_ref()
            .expect("a mock server")
            .requests()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }
}

fn enter() -> Key {
    Key::new(KeyCode::Enter)
}

mod gitops;

// --------------------------------------------------------------------- tests

#[tokio::test]
async fn ctrl_d_opens_a_dialog_and_only_an_explicit_confirm_deletes() {
    let mut h = harness(false, &[], no_extra()).await;
    h.open("po", "web-1").await;
    h.press(Key::ctrl('d'));
    h.settle("the delete dialog", |h| h.root.has_dialog()).await;
    let s = h.screen();
    assert!(s.contains("Delete pod default/web-1"), "{s}");
    assert!(s.contains("Propagation") && s.contains("Force"), "{s}");
    assert!(h.requests(Method::DELETE).is_empty(), "nothing before OK");

    // Esc cancels.
    h.press(Key::new(KeyCode::Esc));
    h.pump().await;
    assert!(!h.root.has_dialog());

    // Enter on the default focus cancels: `ctrl-d`, Enter deletes nothing.
    h.press(Key::ctrl('d'));
    h.settle("the delete dialog", |h| h.root.has_dialog()).await;
    h.press(enter());
    assert!(!h.root.has_dialog());
    h.pump().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.pump().await;
    assert!(h.requests(Method::DELETE).is_empty());

    h.press(Key::ctrl('d'));
    h.settle("the delete dialog again", |h| h.root.has_dialog())
        .await;
    h.press(Key::new(KeyCode::Left)); // Cancel -> Delete
    h.press(enter());
    h.settle("the DELETE request", |h| {
        !h.requests(Method::DELETE).is_empty()
    })
    .await;
    let del = &h.requests(Method::DELETE)[0];
    assert_eq!(del.path, "/api/v1/namespaces/default/pods/web-1");
    assert_eq!(del.json_body().unwrap()["propagationPolicy"], "Background");
    assert_eq!(
        del.json_body().unwrap()["preconditions"]["uid"],
        "uid-web-1"
    );
    h.settle("the flash", |h| {
        h.screen().contains("Deleted pods default/web-1")
    })
    .await;
}

/// ROADMAP principle 4: a volume takes its data with it.
#[tokio::test]
async fn deleting_a_persistent_volume_needs_its_name_typed() {
    let mut h = harness(false, &[], no_extra()).await;
    h.open("pv", "data-7").await;
    h.press(Key::ctrl('d'));
    h.settle("the delete dialog", |h| h.root.has_dialog()).await;
    h.press(Key::new(KeyCode::Left)); // Cancel -> Delete
    h.press(enter());
    h.settle("the typed confirmation", |h| {
        h.screen().contains("Type data-7 to confirm")
    })
    .await;
    assert!(h.requests(Method::DELETE).is_empty());
    h.type_text("data-7");
    h.press(enter());
    h.settle("the DELETE request", |h| {
        !h.requests(Method::DELETE).is_empty()
    })
    .await;
}

#[tokio::test]
async fn read_only_mode_blocks_mutating_keys_with_a_flash() {
    let mut h = harness(true, &[], no_extra()).await;
    h.open("po", "web-1").await;
    h.press(Key::ctrl('d'));
    h.settle("the read-only flash", |h| h.screen().contains("read-only"))
        .await;
    assert!(!h.root.has_dialog());
    assert!(h.requests(Method::DELETE).is_empty());
    // And the hints do not advertise mutating keys.
    assert!(!h.screen().contains("<ctrl-d>"));
}

/// ARC-1: a reload that switches read-only on, by either config file, also ends
/// the action dialogs that were open, as `:readonly on` does.
#[tokio::test]
async fn a_reload_to_read_only_voids_an_open_delete_dialog() {
    for file in ["config.yaml", "clusters/default/default/config.yaml"] {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".config/k9rs");
        std::fs::create_dir_all(&dir).unwrap();
        let env = k9rs_config::Env::new(k9rs_config::Os::Linux, home.path());
        let mut h = harness_with(&[], no_extra(), |cfg| {
            cfg.config_dir = Some(dir.clone());
            cfg.source = Some(k9rs::controller::ConfigSource {
                env,
                cli: k9rs_config::CliOverrides::default(),
            });
        })
        .await;
        h.open("po", "web-1").await;
        h.press(Key::ctrl('d'));
        h.settle("the delete dialog", |h| h.root.has_dialog()).await;

        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "k9s:\n  readOnly: true\n").unwrap();
        h.ctl.handle(CtlMsg::ConfigChanged).await;
        h.pump().await;

        h.press(Key::new(KeyCode::Left)); // Cancel -> Delete
        h.press(enter());
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            h.pump().await;
        }
        assert!(h.requests(Method::DELETE).is_empty(), "{file}");
        h.press(Key::ctrl('d'));
        h.settle("the read-only flash", |h| {
            h.screen().contains("read-only mode")
        })
        .await;
    }
}

#[tokio::test]
async fn a_reload_that_takes_back_the_override_restores_read_only() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/k9rs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.yaml");
    let locked = "k9s:\n  readOnly: true\n";
    let may_lift = format!("{locked}k9rs:\n  allowReadOnlyOverride: true\n");
    std::fs::write(&path, may_lift).unwrap();
    let env = k9rs_config::Env::new(k9rs_config::Os::Linux, home.path());
    let mut h = harness_with(&[], no_extra(), |cfg| {
        cfg.state.read_only = true;
        cfg.allow_read_only_override = true;
        cfg.config_dir = Some(dir.clone());
        cfg.source = Some(k9rs::controller::ConfigSource {
            env,
            cli: k9rs_config::CliOverrides::default(),
        });
    })
    .await;
    h.open("po", "web-1").await;
    h.ctl.handle(CtlMsg::Command("readonly off".into())).await;
    h.settle("the question", |h| h.root.has_dialog()).await;
    h.press(Key::new(KeyCode::Left));
    h.press(enter());
    h.settle("writes on", |h| h.screen().contains("<ctrl-d>"))
        .await;

    std::fs::write(&path, locked).unwrap();
    h.ctl.handle(CtlMsg::ConfigChanged).await;
    h.pump().await;
    h.press(Key::ctrl('d'));
    h.settle("the read-only flash", |h| {
        h.screen().contains("read-only mode")
    })
    .await;
    assert!(!h.root.has_dialog());
}

#[tokio::test]
async fn scale_dialog_is_prefilled_and_patches_the_scale_subresource() {
    let mut h = harness(false, &[], no_extra()).await;
    h.open("deploy", "web").await;
    h.press(Key::new(KeyCode::Char('s')));
    h.settle("scale dialog", |h| h.root.has_dialog()).await;
    let s = h.screen();
    assert!(s.contains("Scale deployment default/web"), "{s}");
    assert!(
        s.contains("Replicas: 2"),
        "prefilled with the current count\n{s}"
    );
    h.press(Key::new(KeyCode::Backspace));
    h.type_text("5");
    h.press(enter());
    h.settle("scale patch", |h| {
        h.requests(Method::PATCH)
            .iter()
            .any(|r| r.path.ends_with("/scale"))
    })
    .await;
    let r = h
        .requests(Method::PATCH)
        .into_iter()
        .find(|r| r.path.ends_with("/scale"))
        .unwrap();
    assert_eq!(
        r.path,
        "/apis/apps/v1/namespaces/default/deployments/web/scale"
    );
    assert_eq!(r.json_body().unwrap(), json!({"spec":{"replicas":5}}));
}

#[tokio::test]
async fn deleting_a_node_requires_typing_its_name() {
    let mut h = harness(false, &[], no_extra()).await;
    h.open("no", "n1").await;
    h.press(Key::ctrl('d'));
    h.settle("options", |h| h.root.has_dialog()).await;
    h.press(Key::new(KeyCode::Char('y')));
    h.settle("type-name dialog", |h| h.screen().contains("to confirm"))
        .await;
    assert!(h.requests(Method::DELETE).is_empty());
    // A wrong name does not confirm.
    h.type_text("n2");
    h.press(enter());
    h.pump().await;
    assert!(h.screen().contains("does not match"));
    assert!(h.requests(Method::DELETE).is_empty());
    h.press(Key::new(KeyCode::Backspace));
    h.type_text("1");
    h.press(enter());
    h.settle("DELETE node", |h| !h.requests(Method::DELETE).is_empty())
        .await;
    assert_eq!(h.requests(Method::DELETE)[0].path, "/api/v1/nodes/n1");
}

#[tokio::test]
async fn marked_pods_are_deleted_together_after_typing_the_count() {
    let mut h = harness(false, &[], no_extra()).await;
    h.open("po", "web-2").await;
    h.press(Key::new(KeyCode::Char(' ')));
    h.press(Key::new(KeyCode::Char('j')));
    h.press(Key::new(KeyCode::Char(' ')));
    h.press(Key::ctrl('d'));
    h.settle("options", |h| h.root.has_dialog()).await;
    assert!(h.screen().contains("2 pods"));
    h.press(Key::new(KeyCode::Char('y')));
    h.settle("type-name", |h| h.screen().contains("Type delete 2"))
        .await;
    h.type_text("delete 2");
    h.press(enter());
    h.settle("two DELETEs", |h| h.requests(Method::DELETE).len() == 2)
        .await;
    let mut paths: Vec<_> = h
        .requests(Method::DELETE)
        .into_iter()
        .map(|r| r.path)
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "/api/v1/namespaces/default/pods/web-1",
            "/api/v1/namespaces/default/pods/web-2"
        ]
    );
    for r in h.requests(Method::DELETE) {
        let name = r.path.rsplit('/').next().unwrap();
        assert_eq!(
            r.json_body().unwrap()["preconditions"]["uid"],
            format!("uid-{name}")
        );
    }
}

/// `web-1` is recreated while the confirmation is open: the watch brings the
/// new object, and the server refuses the delete meant for the old one.
#[tokio::test]
async fn a_delete_confirmed_after_the_object_was_recreated_spares_the_new_one() {
    let deleted = Arc::new(Mutex::new(false));
    let seen = Arc::clone(&deleted);
    let mut watched = false;
    let extra: Handler = Box::new(move |req| {
        if req.method == Method::DELETE {
            let uid = req.json_body().unwrap_or_default()["preconditions"]["uid"].clone();
            if !uid.is_null() && uid != "uid-new" {
                return Some(Reply::status(409, "Conflict", "Precondition failed"));
            }
            *seen.lock().unwrap() = true;
        }
        if req.is_watch() && req.path.ends_with("/pods") && !watched {
            watched = true;
            let mut new = pod("web-1");
            new["metadata"]["uid"] = "uid-new".into();
            new["metadata"]["resourceVersion"] = "11".into();
            return Some(Reply::Delayed(
                Duration::from_millis(300),
                Box::new(Reply::Watch(vec![watch_event("MODIFIED", new)])),
            ));
        }
        None
    });
    let mut h = harness(false, &[], extra).await;
    h.open("po", "web-1").await;
    h.press(Key::ctrl('d'));
    h.settle("the delete dialog", |h| h.root.has_dialog()).await;
    for _ in 0..60 {
        h.pump().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    h.press(Key::new(KeyCode::Left)); // Cancel -> Delete
    h.press(enter());
    h.settle("the refusal", |h| {
        h.screen().contains("changed since you selected it")
    })
    .await;
    assert!(!*deleted.lock().unwrap(), "the new web-1 was deleted");
}

// ------------------------------------------------------------------- plugins

#[derive(Default)]
struct FakeRunner {
    fg: Mutex<Vec<CommandSpec>>,
    bg: Mutex<Vec<CommandSpec>>,
}

impl Runner for FakeRunner {
    fn foreground(&self, spec: &CommandSpec) -> std::io::Result<Option<i32>> {
        self.fg.lock().unwrap().push(spec.clone());
        Ok(Some(0))
    }
    fn background(&self, spec: &CommandSpec) -> std::io::Result<Captured> {
        self.bg.lock().unwrap().push(spec.clone());
        Ok(Captured {
            code: Some(0),
            output: "plugin says hi\n".into(),
        })
    }
}

fn with_plugins(h: &mut Harness, yaml: &str) -> Arc<FakeRunner> {
    let plugins: Plugins = serde_saphyr::from_str(yaml).unwrap();
    let keys = k9rs::keys::Keys::default().builtin_keys();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let (set, warnings) = PluginSet::from_config(&plugins, &keys);
    assert!(warnings.is_empty(), "{warnings:?}");
    let runner = Arc::new(FakeRunner::default());
    h.ctl.set_runtime(Runtime {
        suspend: Arc::new(InlineSuspend),
        runner: runner.clone(),
        plugins: Arc::new(set),
        ..Runtime::default()
    });
    runner
}

#[tokio::test]
async fn plugin_key_builds_the_expected_argv_without_spawning() {
    let mut h = harness(false, &[], no_extra()).await;
    let runner = with_plugins(
        &mut h,
        r"
plugins:
  who:
    shortCut: Ctrl-T
    description: who am i
    scopes: [pods]
    command: echo
    args: [$NAMESPACE, $NAME, $COL-STATUS, $CONTEXT, $FILTER]
  other:
    shortCut: Ctrl-Y
    scopes: [deployments]
    command: echo
",
    );
    h.open("po", "web-1").await;
    h.settle("plugin hint", |h| h.screen().contains("who am i"))
        .await;
    h.press(Key::ctrl('y')); // other scope: ignored
    h.press(Key::ctrl('t'));
    h.settle("plugin run", |_| !runner.fg.lock().unwrap().is_empty())
        .await;
    let spec = runner.fg.lock().unwrap()[0].clone();
    assert_eq!(spec.program, "echo");
    assert_eq!(
        spec.args,
        ["default", "web-1", "Running", "default", "web-1"],
        "FILTER falls back to the name"
    );
    assert_eq!(runner.fg.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn plugin_inputs_confirm_and_background_output_viewer() {
    let mut h = harness(false, &[], no_extra()).await;
    let runner = with_plugins(
        &mut h,
        r"
plugins:
  ask:
    shortCut: Ctrl-T
    scopes: [all]
    background: true
    command: tool
    args: [--msg, $INPUT_MSG, $NAME]
    inputs:
      - {name: msg, type: string, default: hello, required: true}
",
    );
    h.open("po", "web-1").await;
    h.press(Key::ctrl('t'));
    h.settle("input form", |h| h.screen().contains("Plugin ask"))
        .await;
    h.press(Key::new(KeyCode::Char('!')));
    h.press(enter()); // single field: submit
    h.settle("confirm", |h| h.screen().contains("Run plugin ask?"))
        .await;
    assert!(
        runner.bg.lock().unwrap().is_empty(),
        "{:?}",
        runner.bg.lock().unwrap()
    );
    h.press(Key::new(KeyCode::Char('y')));
    h.settle("viewer", |h| h.screen().contains("plugin says hi"))
        .await;
    assert_eq!(
        runner.bg.lock().unwrap()[0].args,
        ["--msg", "hello!", "web-1"]
    );
    assert!(
        runner.fg.lock().unwrap().is_empty(),
        "{:?}",
        runner.fg.lock().unwrap()
    );
}

#[tokio::test]
async fn dangerous_plugins_need_the_name_typed_and_hide_in_read_only() {
    let yaml = r"
plugins:
  nuke:
    shortCut: Ctrl-T
    scopes: [pods]
    dangerous: true
    command: nuke
    args: [$NAME]
";
    let mut h = harness(false, &[], no_extra()).await;
    let runner = with_plugins(&mut h, yaml);
    h.open("po", "web-1").await;
    h.press(Key::ctrl('t'));
    h.settle("type-name", |h| h.screen().contains("Type web-1"))
        .await;
    h.type_text("web-1");
    h.press(enter());
    h.settle("run", |_| !runner.fg.lock().unwrap().is_empty())
        .await;
    assert_eq!(runner.fg.lock().unwrap()[0].args, ["web-1"]);

    let mut ro = harness(true, &[], no_extra()).await;
    let runner = with_plugins(&mut ro, yaml);
    ro.open("po", "web-1").await;
    ro.press(Key::ctrl('t'));
    ro.pump().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    ro.pump().await;
    assert!(!ro.root.has_dialog());
    assert!(
        runner.fg.lock().unwrap().is_empty(),
        "{:?}",
        runner.fg.lock().unwrap()
    );
}

/// SEC-4: a value from the cluster that a shell script would run is put to
/// the user first.
#[tokio::test]
async fn a_shell_plugin_asks_before_running_cluster_values_with_shell_syntax() {
    let yaml = r"
plugins:
  where:
    shortCut: Ctrl-T
    scopes: [pods]
    command: bash
    args: [-c, 'echo $COL-NODE']
";
    let hostile: Handler = Box::new(|req| {
        let list = req.method == Method::GET
            && !req.is_watch()
            && (req.path == "/api/v1/pods" || req.path == "/api/v1/namespaces/default/pods");
        list.then(|| {
            let mut p = pod("web-1");
            p["spec"]["nodeName"] = json!("n1;id");
            Reply::list(vec![p], "10")
        })
    });
    let mut h = harness(false, &[], hostile).await;
    let runner = with_plugins(&mut h, yaml);
    h.open("po", "web-1").await;
    h.press(Key::ctrl('t'));
    h.settle("the warning", |h| h.root.has_dialog()).await;
    let s = h.screen();
    assert!(s.contains("the shell will interpret $COL-NODE"), "{s}");
    h.press(enter()); // Cancel is the default.
    h.pump().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        runner.fg.lock().unwrap().is_empty(),
        "{:?}",
        runner.fg.lock().unwrap()
    );
}

// -------------------------------------------------------------------- editor

#[cfg(unix)]
mod editor {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn script(dir: &Path, body: &str) -> String {
        let path = dir.join("editor.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn set_editor(h: &mut Harness, editor: String) {
        h.ctl.set_runtime(Runtime {
            suspend: Arc::new(InlineSuspend),
            editor,
            ..Runtime::default()
        });
    }

    fn apply_requests(h: &Harness) -> Vec<RecordedRequest> {
        h.requests(Method::PATCH)
            .into_iter()
            .filter(|r| !r.path.ends_with("/scale"))
            .collect()
    }

    #[tokio::test]
    async fn edit_sends_the_change_as_a_merge_patch() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(false, &[], no_extra()).await;
        // `sed -i.bak` works with both GNU and BSD sed.
        set_editor(
            &mut h,
            script(
                dir.path(),
                "sed -i.bak 's/replicas: 2/replicas: 4/' \"$1\" && rm -f \"$1.bak\"",
            ),
        );
        h.open("deploy", "web").await;
        h.press(Key::new(KeyCode::Char('e')));
        h.settle("apply request", |h| !apply_requests(h).is_empty())
            .await;
        let r = &apply_requests(&h)[0];
        assert_eq!(r.path, "/apis/apps/v1/namespaces/default/deployments/web");
        assert_eq!(
            r.content_type.as_deref(),
            Some("application/merge-patch+json")
        );
        assert_eq!(r.query_param("fieldManager"), Some("k9rs-edit"));
        let body = r.json_body().unwrap();
        assert_eq!(body["spec"]["replicas"], 4);
        assert_eq!(
            body["metadata"]["resourceVersion"], "7",
            "optimistic concurrency token is sent"
        );
        assert!(
            body["spec"].get("template").is_none(),
            "only the diff is sent"
        );
        h.settle("flash", |h| h.screen().contains("Edited")).await;
    }

    #[tokio::test]
    async fn ctrl_n_uses_the_discovery_of_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(false, &[], no_extra()).await;
        set_editor(&mut h, script(dir.path(), "true"));
        h.open("deploy", "web").await;
        let discovery = |h: &Harness| {
            h.requests(Method::GET)
                .iter()
                .filter(|r| r.path == "/apis" || r.path == "/api/v1")
                .count()
        };
        let before = discovery(&h);
        h.press(Key::ctrl('n'));
        h.settle("flash", |h| h.screen().contains("create cancelled"))
            .await;
        assert_eq!(discovery(&h), before);
    }

    #[tokio::test]
    async fn unchanged_edit_says_so_and_sends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(false, &[], no_extra()).await;
        set_editor(&mut h, script(dir.path(), "true"));
        h.open("deploy", "web").await;
        h.press(Key::new(KeyCode::Char('e')));
        h.settle("flash", |h| h.screen().contains("no changes"))
            .await;
        assert!(apply_requests(&h).is_empty());
    }

    #[tokio::test]
    async fn invalid_yaml_reopens_the_editor_with_the_error_as_comments() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        let mut h = harness(false, &[], no_extra()).await;
        // Run 0 saves broken YAML; run 1 records what it was shown, then fixes it.
        let body = format!(
            r#"n=$(cat "{d}/count" 2>/dev/null || echo 0)
echo $((n+1)) > "{d}/count"
cp "$1" "{d}/seen.$n"
if [ "$n" = 0 ]; then
  printf 'spec: [unclosed\n' > "$1"
else
  sed -i.bak 's/replicas: 2/replicas: 6/' "{d}/orig.yaml"
  grep -v '^#' "{d}/orig.yaml" > "$1"
fi"#
        );
        set_editor(&mut h, script(dir.path(), &body));
        // The pristine text run 1 will "fix": the object as the editor first sees it.
        let obj = deployment();
        std::fs::write(
            dir.path().join("orig.yaml"),
            k9rs_kube::ops::edit_prepare(&obj),
        )
        .unwrap();
        h.open("deploy", "web").await;
        h.press(Key::new(KeyCode::Char('e')));
        h.settle("apply request", |h| !apply_requests(h).is_empty())
            .await;
        let seen = std::fs::read_to_string(dir.path().join("seen.1")).unwrap();
        assert!(seen.starts_with("# "), "error banner first:\n{seen}");
        assert!(seen.contains("not valid YAML"), "{seen}");
        assert!(
            seen.contains("spec: [unclosed"),
            "the user's text is kept:\n{seen}"
        );
        assert_eq!(
            apply_requests(&h)[0].json_body().unwrap()["spec"]["replicas"],
            6
        );
    }

    fn changed_meanwhile(req: &RecordedRequest) -> Option<Reply> {
        let is_patch = req.method == Method::PATCH && !req.path.ends_with("/scale");
        is_patch.then(|| Reply::status(409, "Conflict", "the object has been modified"))
    }

    #[tokio::test]
    async fn an_object_that_changed_meanwhile_is_offered_for_another_edit() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = harness(false, &[], Box::new(changed_meanwhile)).await;
        set_editor(
            &mut h,
            script(
                dir.path(),
                "sed -i.bak 's/replicas: 2/replicas: 4/' \"$1\" && rm -f \"$1.bak\"",
            ),
        );
        h.open("deploy", "web").await;
        h.press(Key::new(KeyCode::Char('e')));
        h.settle("stale picker", |h| h.screen().contains("Object changed"))
            .await;
        let s = h.screen();
        assert!(s.contains("Re-edit") && s.contains("Cancel"), "{s}");
        assert_eq!(apply_requests(&h).len(), 1);
    }
}

// ------------------------------------------------------------------ rollback

#[tokio::test]
async fn deployment_rollback_is_cancelled_by_enter_on_the_default_focus() {
    let mut h = harness(false, &[], no_extra()).await;
    h.open("deploy", "web").await;
    h.press(Key::ctrl('l'));
    h.settle("rollback dialog", |h| h.root.has_dialog()).await;
    assert!(h.screen().contains("Roll back"), "{}", h.screen());
    h.press(enter());
    assert!(!h.root.has_dialog());
    h.pump().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.pump().await;
    assert!(h.requests(Method::PATCH).is_empty());
}

// ----------------------------------------------------------------- busy keys

#[tokio::test]
async fn keys_typed_before_the_dialog_appears_do_not_reach_the_table() {
    // The access review never answers, so the action stays "being prepared".
    let hang: Handler = Box::new(|req| {
        req.path
            .ends_with("selfsubjectaccessreviews")
            .then_some(Reply::Hang)
    });
    let mut h = harness(false, &[], hang).await;
    h.open("po", "web-1").await;
    h.press(Key::ctrl('d'));
    h.settle("the hint", |h| h.screen().contains("working…"))
        .await;
    // Would open the YAML of web-1, or move on and drill into a pod.
    h.type_text("yj");
    h.press(enter());
    h.pump().await;
    assert_eq!(h.root.depth(), 1, "{}", h.screen());
    // Esc gives the keyboard back.
    h.press(Key::new(KeyCode::Esc));
    h.pump().await;
    assert!(!h.screen().contains("working…"));
    h.press(Key::new(KeyCode::Char('y')));
    h.settle("yaml", |h| h.root.depth() == 2).await;
}

#[tokio::test]
async fn an_rbac_denied_action_is_hidden_explains_why_and_releases_the_keys() {
    let mut h = harness(false, &[("delete", "pods")], no_extra()).await;
    h.open("po", "web-1").await;
    h.settle("hints", |h| h.screen().contains("<e> edit")).await;
    let s = h.screen();
    assert!(
        !s.contains("<ctrl-d>"),
        "denied actions are not advertised\n{s}"
    );
    h.press(Key::ctrl('d'));
    h.settle("the denial", |h| {
        h.screen().contains("you cannot delete pods")
    })
    .await;
    assert!(!h.root.has_dialog());
    assert!(h.requests(Method::DELETE).is_empty());
    assert!(!h.screen().contains("working…"));
    h.press(Key::new(KeyCode::Char('y')));
    h.settle("yaml", |h| h.root.depth() == 2).await;
}
