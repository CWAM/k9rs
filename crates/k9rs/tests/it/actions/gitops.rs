//! Flux CD and Argo CD actions (ADR-0012) end to end, on the stateful fake
//! API server with its Flux and Argo CD fixtures: keys → dialogs → the
//! objects as the server keeps them.

use k9rs_fakeapi::{FakeApi, GITOPS_FIXTURES, Key as ObjectKey, Options};
use k9rs_tui::KeySpec;

use super::*;

/// A harness on the fake API server with the Flux and Argo CD fixtures;
/// `deny` as [`Options::deny`].
async fn gitops(read_only: bool, deny: &[&str]) -> Harness {
    let (_, api) = FakeApi::start(Options {
        extra_fixtures: vec![GITOPS_FIXTURES.into()],
        deny: deny.iter().map(|d| (*d).to_owned()).collect(),
        ..Options::default()
    })
    .await
    .unwrap();
    let config = kube::Config::new(api.url().parse().unwrap());
    let client = kube::Client::try_from(config).unwrap();
    let mut h = harness_on(client, |cfg| cfg.state.read_only = read_only).await;
    h.api = Some(api);
    h
}

fn key(spec: &str) -> Key {
    spec.parse::<KeySpec>().unwrap().keys()[0]
}

impl Harness {
    fn api(&self) -> &FakeApi {
        self.api.as_ref().expect("the fake API server")
    }

    /// The object `group`/`plural` `default/name` as the server has it.
    fn object(&self, group: &str, plural: &str, name: &str) -> Value {
        let key = ObjectKey {
            group: group.into(),
            plural: plural.into(),
            ns: "default".into(),
            name: name.into(),
        };
        self.api().store().get(&key).expect("object")
    }

    fn kustomization(&self, name: &str) -> Value {
        self.object("kustomize.toolkit.fluxcd.io", "kustomizations", name)
    }

    fn application(&self, name: &str) -> Value {
        self.object("argoproj.io", "applications", name)
    }

    /// The server's resource version: it moves with every write.
    fn rv(&self) -> u64 {
        self.api().store().rv()
    }

    async fn flash(&mut self, text: &str) {
        let text = text.to_owned();
        self.settle(&format!("the flash {text:?}"), move |h| {
            h.screen().contains(&text)
        })
        .await;
    }

    async fn dialog(&mut self, text: &str) {
        let text = text.to_owned();
        self.settle(&format!("the dialog {text:?}"), move |h| {
            h.root.has_dialog() && h.screen().contains(&text)
        })
        .await;
    }
}

fn annotation<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.pointer("/metadata/annotations")?.get(key)?.as_str()
}

const REQUESTED_AT: &str = "reconcile.fluxcd.io/requestedAt";

#[tokio::test]
async fn r_asks_flux_to_reconcile_a_kustomization() {
    let mut h = gitops(false, &[]).await;
    h.open("kustomizations", "monitoring").await;
    let s = h.screen();
    k9rs_testkit::insta::assert_snapshot!("kustomizations_table", s);
    for column in ["READY", "SUSPENDED", "MESSAGE", "REVISION"] {
        assert!(s.contains(column), "{s}");
    }
    h.press(key("r"));
    h.flash("reconcile requested: default/apps").await;
    assert!(!h.root.has_dialog());
    let at = annotation(&h.kustomization("apps"), REQUESTED_AT)
        .expect("requestedAt")
        .to_owned();
    assert!(at.parse::<jiff::Timestamp>().is_ok(), "{at}");
    assert!(annotation(&h.kustomization("monitoring"), REQUESTED_AT).is_none());
}

#[tokio::test]
async fn s_suspends_a_kustomization_and_resumes_it() {
    let mut h = gitops(false, &[]).await;
    h.open("kustomizations", "monitoring").await;
    h.press(key("s"));
    h.flash("suspended: default/apps").await;
    assert_eq!(h.kustomization("apps")["spec"]["suspend"], true);
    // The watch brings the change before `s` reads the row again.
    h.settle("the row to say suspended", |h| {
        h.screen()
            .lines()
            .any(|l| l.contains("apps") && l.contains("true"))
    })
    .await;
    h.press(key("s"));
    h.flash("resumed: default/apps").await;
    let ks = h.kustomization("apps");
    assert_eq!(ks["spec"]["suspend"], false);
    assert!(annotation(&ks, REQUESTED_AT).is_some(), "{ks}");
}

#[tokio::test]
async fn marked_kustomizations_are_reconciled_together() {
    let mut h = gitops(false, &[]).await;
    h.open("kustomizations", "monitoring").await;
    h.press(Key::new(KeyCode::Char(' ')));
    h.press(Key::new(KeyCode::Char('j')));
    h.press(Key::new(KeyCode::Char(' ')));
    h.press(key("r"));
    h.flash("2/2 done").await;
    assert!(annotation(&h.kustomization("apps"), REQUESTED_AT).is_some());
    assert!(annotation(&h.kustomization("infra"), REQUESTED_AT).is_some());
    assert!(annotation(&h.kustomization("monitoring"), REQUESTED_AT).is_none());
}

#[tokio::test]
async fn read_only_mode_reconciles_nothing() {
    let mut h = gitops(true, &[]).await;
    h.open("kustomizations", "monitoring").await;
    let before = h.rv();
    for k in ["r", "s"] {
        h.press(key(k));
        h.flash("read-only mode").await;
    }
    assert_eq!(h.rv(), before);
    assert!(annotation(&h.kustomization("apps"), REQUESTED_AT).is_none());
}

#[tokio::test]
async fn a_denied_patch_greys_reconcile_out() {
    let mut h = gitops(false, &["patch"]).await;
    h.open("kustomizations", "monitoring").await;
    h.press(key("r"));
    h.flash("Reconcile is not allowed").await;
    assert!(annotation(&h.kustomization("apps"), REQUESTED_AT).is_none());
}

#[tokio::test]
async fn sync_with_prune_needs_the_name_typed_and_cancelling_sends_nothing() {
    let mut h = gitops(false, &[]).await;
    h.open("applications", "guestbook").await;
    let s = h.screen();
    k9rs_testkit::insta::assert_snapshot!("applications_table", s);
    for column in ["SYNC", "HEALTH", "REVISION", "AUTO-SYNC"] {
        assert!(s.contains(column), "{s}");
    }
    let before = h.rv();
    // `billing` comes first; cancelled, nothing is sent.
    h.press(key("shift-z"));
    h.dialog("Sync application default/billing").await;
    h.press(Key::new(KeyCode::Esc));
    h.pump().await;
    assert!(!h.root.has_dialog());

    h.press(Key::new(KeyCode::Char('j')));
    h.press(key("shift-z"));
    h.dialog("Sync application default/guestbook").await;
    assert!(h.screen().contains("options: CreateNamespace=true"));
    h.press(Key::new(KeyCode::Up)); // Cancel -> Sync
    h.press(Key::new(KeyCode::Up)); // Sync -> Prune
    h.press(Key::new(KeyCode::Char(' ')));
    h.press(Key::new(KeyCode::Char('y')));
    h.dialog("Type guestbook to confirm").await;
    // Cancelling the typed confirmation sends nothing either.
    h.press(Key::new(KeyCode::Esc));
    h.pump().await;
    assert_eq!(h.rv(), before);
    assert!(h.application("guestbook").get("operation").is_none());

    h.press(key("shift-z"));
    h.dialog("Sync application default/guestbook").await;
    h.press(Key::new(KeyCode::Up));
    h.press(Key::new(KeyCode::Up));
    h.press(Key::new(KeyCode::Char(' ')));
    h.press(Key::new(KeyCode::Char('y')));
    h.dialog("Type guestbook to confirm").await;
    h.type_text("guestbook");
    h.press(enter());
    h.flash("sync with prune requested: default/guestbook")
        .await;
    let op = h.application("guestbook")["operation"].clone();
    assert_eq!(op["initiatedBy"]["username"], "k9rs");
    assert_eq!(op["sync"]["prune"], true);
    assert_eq!(op["sync"]["syncOptions"], json!(["CreateNamespace=true"]));
    assert_eq!(op["retry"], json!({"limit": 3}));

    // One sync at a time, once the watch has brought the operation: until
    // then the dialog may still open, and is cancelled.
    let refused = "sync default/guestbook: an operation is already in progress";
    for _ in 0..20 {
        h.press(key("shift-z"));
        h.settle("a refusal or the dialog", |h| {
            h.root.has_dialog() || h.screen().contains(refused)
        })
        .await;
        if !h.root.has_dialog() {
            return;
        }
        h.press(Key::new(KeyCode::Esc));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no refusal\n{}", h.screen());
}

/// The Application changes while the dialog is open: the patch pinned to
/// what the dialog showed is refused, read again and sent once more.
#[tokio::test]
async fn a_sync_confirmed_after_the_application_changed_is_retried() {
    let mut h = gitops(false, &[]).await;
    h.open("applications", "guestbook").await;
    h.press(key("shift-z"));
    h.dialog("Sync application default/billing").await;
    let res = h
        .api()
        .store()
        .find("argoproj.io", "v1alpha1", "applications")
        .unwrap();
    h.api()
        .store()
        .update(&res, Some("default"), "billing", |app| {
            app["metadata"]["labels"] = json!({"team": "payments"});
            Ok(())
        })
        .unwrap();
    h.press(Key::new(KeyCode::Char('y')));
    h.flash("sync requested: default/billing").await;
    let app = h.application("billing");
    assert_eq!(app["operation"]["sync"]["prune"], false);
    assert_eq!(app["metadata"]["labels"]["team"], "payments");
}

#[tokio::test]
async fn s_turns_auto_sync_off_and_back_on() {
    let mut h = gitops(false, &[]).await;
    h.open("applications", "guestbook").await;
    h.press(Key::new(KeyCode::Char('j')));
    h.press(key("s"));
    h.dialog("Auto-sync off for application default/guestbook")
        .await;
    h.press(Key::new(KeyCode::Char('y')));
    h.flash("auto-sync off: default/guestbook").await;
    let app = h.application("guestbook");
    assert!(app.pointer("/spec/syncPolicy/automated").is_none(), "{app}");
    let stash = annotation(&app, "k9rs.dev/argocd-automated").expect("stash");
    assert_eq!(
        serde_json::from_str::<Value>(stash).unwrap(),
        json!({"prune": true, "selfHeal": true})
    );

    h.settle("the row to say auto-sync is off", |h| {
        h.screen()
            .lines()
            .any(|l| l.contains("guestbook") && l.contains("false"))
    })
    .await;
    h.press(key("s"));
    h.dialog("Auto-sync on for application default/guestbook")
        .await;
    h.press(Key::new(KeyCode::Char('y')));
    h.flash("auto-sync on: default/guestbook").await;
    let app = h.application("guestbook");
    assert_eq!(
        app["spec"]["syncPolicy"]["automated"],
        json!({"prune": true, "selfHeal": true})
    );
    assert!(annotation(&app, "k9rs.dev/argocd-automated").is_none());
}

#[tokio::test]
async fn an_application_set_offers_auto_sync_but_no_sync() {
    let mut h = gitops(false, &[]).await;
    h.open("applicationsets", "teams").await;
    let before = h.rv();
    h.press(key("shift-z"));
    h.pump().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.pump().await;
    assert!(!h.root.has_dialog(), "{}", h.screen());
    assert_eq!(h.rv(), before);

    h.press(key("s"));
    h.dialog("Auto-sync off for applicationset default/teams")
        .await;
    assert!(h.screen().contains("create-only"));
    h.press(Key::new(KeyCode::Char('y')));
    h.flash("auto-sync off: default/teams").await;
    let set = h.object("argoproj.io", "applicationsets", "teams");
    assert_eq!(set["spec"]["syncPolicy"]["applicationsSync"], "create-only");
}

#[tokio::test]
async fn shift_r_hard_refreshes_an_application() {
    let mut h = gitops(false, &[]).await;
    h.open("applications", "guestbook").await;
    h.press(key("shift-r"));
    h.flash("hard refresh requested: default/billing").await;
    let app = h.application("billing");
    assert_eq!(annotation(&app, "argocd.argoproj.io/refresh"), Some("hard"));
}

/// A plugin on Shift-R keeps it on Kustomizations, where `r` reconciles, and
/// loses it on Applications, where Shift-R is a hard refresh; with
/// `override: true` it keeps it there too.
#[tokio::test]
async fn gitops_keys_shadow_plugins_on_their_kinds_only() {
    let mut h = gitops(false, &[]).await;
    let runner = with_plugins(
        &mut h,
        r"
plugins:
  flux-reconcile:
    shortCut: Shift-R
    description: flux reconcile
    scopes: [kustomizations]
    command: flux
  argocd-refresh:
    shortCut: Shift-R
    description: argocd refresh
    scopes: [applications]
    command: argocd
  argocd-sync:
    shortCut: Shift-Z
    override: true
    description: argocd sync
    scopes: [applications]
    command: argocd
",
    );
    h.open("kustomizations", "monitoring").await;
    h.settle("the plugin hint", |h| h.screen().contains("flux reconcile"))
        .await;
    h.press(key("shift-r"));
    h.settle("the plugin", |_| !runner.fg.lock().unwrap().is_empty())
        .await;
    assert_eq!(runner.fg.lock().unwrap()[0].program, "flux");

    h.open("applications", "guestbook").await;
    let s = h.screen();
    assert!(
        !s.contains("argocd refresh") && s.contains("hard refresh"),
        "{s}"
    );
    assert!(s.contains("argocd sync"), "{s}");
    h.press(key("shift-r"));
    h.flash("hard refresh requested: default/billing").await;
    h.press(key("shift-z"));
    h.settle("the overriding plugin", |_| {
        runner.fg.lock().unwrap().len() == 2
    })
    .await;
    assert_eq!(runner.fg.lock().unwrap()[1].program, "argocd");
    assert!(!h.root.has_dialog());
}
