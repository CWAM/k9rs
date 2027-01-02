//! A slow API server or credential plugin does not hold up other messages, and
//! what arrives for a context since left is dropped.

use std::path::PathBuf;
use std::time::Duration;

use k9rs::controller::{AppController, ControllerConfig};
use k9rs::msg::{CtlMsg, UiCmd};
use k9rs_core::Action;
use k9rs_fakeapi::{CONTEXT_KUBE_SYSTEM, FakeApi, Options};
use k9rs_kube::Kubeconfigs;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// How long an access review takes: under the second opening a table waits.
const SLOW: Duration = Duration::from_millis(700);

struct App {
    api: FakeApi,
    // Only the `credentials` tests, which need `sh`, read this and `actions`.
    // `actions` must be held everywhere: it keeps the channel open.
    #[cfg_attr(not(unix), expect(dead_code))]
    kubeconfig: PathBuf,
    ctl: UnboundedSender<CtlMsg>,
    ui: UnboundedReceiver<UiCmd>,
    #[cfg_attr(not(unix), expect(dead_code))]
    actions: UnboundedReceiver<Action>,
    _dir: tempfile::TempDir,
}

/// A controller running on the fake API server, showing pods.
async fn app() -> App {
    let (_, api) = FakeApi::start(Options::default()).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let kubeconfig = dir.path().join("config");
    api.write_kubeconfig(&kubeconfig).unwrap();
    let cfg = ControllerConfig::new(Kubeconfigs::load(&[&kubeconfig]).unwrap());
    let (ui_tx, ui) = unbounded_channel();
    let (act_tx, actions) = unbounded_channel();
    let (ctl, rx) = unbounded_channel();
    tokio::spawn(AppController::new(cfg, ui_tx, act_tx).run(rx));
    ctl.send(CtlMsg::Start).unwrap();
    let mut app = App {
        api,
        kubeconfig,
        ctl,
        ui,
        actions,
        _dir: dir,
    };
    assert_eq!(app.table().await, "pods(default)");
    app
}

impl App {
    fn command(&self, line: &str) {
        self.ctl.send(CtlMsg::Command(line.into())).unwrap();
    }

    async fn ui(&mut self) -> UiCmd {
        tokio::time::timeout(Duration::from_secs(10), self.ui.recv())
            .await
            .expect("timed out")
            .expect("controller gone")
    }

    /// The title of the next table pushed.
    async fn table(&mut self) -> String {
        loop {
            if let UiCmd::PushTable { title, .. } = self.ui().await {
                return title;
            }
        }
    }

    /// `:readonly on` is answered before any table is pushed.
    async fn answers_first(&mut self) {
        self.command("readonly on");
        loop {
            match self.ui().await {
                UiCmd::ReadOnly(true) => return,
                UiCmd::PushTable { title, .. } => panic!("{title} opened first"),
                _ => {}
            }
        }
    }

    /// The titles of the tables pushed during `wait`.
    async fn tables_within(&mut self, wait: Duration) -> Vec<String> {
        let mut titles = Vec::new();
        let _ = tokio::time::timeout(wait, async {
            loop {
                if let UiCmd::PushTable { title, .. } = self.ui().await {
                    titles.push(title);
                }
            }
        })
        .await;
        titles
    }

    /// The status and error texts reported so far.
    #[cfg(unix)]
    fn reported(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.actions.try_recv().ok())
            .filter_map(|a| match a {
                Action::Status(s) | Action::Error(s) => Some(s),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test]
async fn a_slow_access_review_holds_up_no_other_message() {
    let mut app = app().await;
    app.api.set_access_review_delay(SLOW);
    app.command("deploy");
    app.answers_first().await;
    assert_eq!(app.table().await, "deployments(default)");
}

#[tokio::test]
async fn a_table_asked_of_a_context_since_left_is_not_opened() {
    let mut app = app().await;
    app.api.set_access_review_delay(SLOW);
    app.command("deploy");
    app.command(&format!("ctx {CONTEXT_KUBE_SYSTEM}"));
    let titles = app.tables_within(SLOW * 4).await;
    assert_eq!(titles, ["pods(kube-system)"]);
}

#[cfg(unix)]
mod credentials {
    use super::*;

    /// The kubeconfig's user now gets its token from a plugin that takes a
    /// second.
    fn slow_plugin(app: &App) {
        let token = r#"{"apiVersion":"client.authentication.k8s.io/v1","kind":"ExecCredential","status":{"token":"new"}}"#;
        let user = format!(
            "    exec:\n      apiVersion: client.authentication.k8s.io/v1\n      \
             command: sh\n      interactiveMode: Never\n      \
             args: [\"-c\", 'sleep 1; echo ''{token}''']\n"
        );
        let old = std::fs::read_to_string(&app.kubeconfig).unwrap();
        let new = old.replace("    token: fake-token\n", &user);
        assert_ne!(old, new);
        std::fs::write(&app.kubeconfig, new).unwrap();
        app.ctl.send(CtlMsg::KubeconfigChanged).unwrap();
    }

    #[tokio::test]
    async fn a_slow_plugin_holds_up_no_other_message() {
        let mut app = app().await;
        app.reported();
        slow_plugin(&app);
        app.answers_first().await;
        assert!(!app.reported().contains(&"credentials reloaded".to_owned()));
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(Action::Status(s)) = app.actions.recv().await
                    && s == "credentials reloaded"
                {
                    break;
                }
            }
        })
        .await
        .expect("never reloaded");
    }

    #[tokio::test]
    async fn credentials_for_a_context_since_left_are_dropped() {
        let mut app = app().await;
        app.reported();
        slow_plugin(&app);
        app.command(&format!("ctx {CONTEXT_KUBE_SYSTEM}"));
        assert_eq!(app.table().await, "pods(kube-system)");
        tokio::time::sleep(Duration::from_secs(2)).await;
        let reported = app.reported();
        assert!(
            !reported.iter().any(|s| s.contains("credentials")),
            "{reported:?}"
        );
    }
}
