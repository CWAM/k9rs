//! Events tab, config warnings, limited RBAC, kubeconfig reload, the read-only
//! switch and credential plugins that prompt, against the real binary.
#![cfg(unix)]

use std::path::Path;

use k9rs_e2e::pty::{Session, Term, k9rs_binary};
use k9rs_fakeapi::{CONTEXT, FakeApi, Options, kubeconfig_for};
use serde_json::{Value, json};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn command(term: &mut Term, line: &str) {
    term.send(":");
    term.send(line);
    term.send("\r");
}

fn event(name: &str, uid: &Value, message: &str) -> Value {
    json!({
        "metadata": {"name": name},
        "involvedObject": {"kind": "Pod", "name": "crashloop", "namespace": "default", "uid": uid},
        "type": "Warning", "reason": "BackOff", "message": message, "count": 3,
        "lastTimestamp": "2026-01-02T03:04:05Z",
    })
}

#[test]
fn shift_e_shows_only_this_objects_events_and_follows_them() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let store = s.api.store();
    let events = store.find("", "v1", "events").unwrap();
    let uid = store
        .list("", "pods", Some("default"))
        .1
        .iter()
        .find_map(|p| (p["metadata"]["name"] == "crashloop").then(|| p["metadata"]["uid"].clone()));
    let uid = uid.expect("crashloop fixture");
    let create = |e: Value| {
        store.create(&events, Some("default"), e).unwrap();
    };
    create(event("mine", &uid, "first-own-event"));
    create(event("other", &json!("someone-else"), "foreign-event"));
    s.term.send("/crashloop\r");
    s.term.expect("pods(default) /crashloop");
    s.term.send("E");
    s.term.expect("events(crashloop)");
    s.term.expect("first-own-event");
    assert!(!s.term.screen().contains("foreign-event"));
    let mut later = event("newer", &uid, "second-own-event");
    later["lastTimestamp"] = json!("2026-06-02T03:04:05Z");
    create(later);
    let screen = s.term.expect("second-own-event");
    let row = |needle: &str| screen.lines().position(|l| l.contains(needle)).unwrap();
    assert!(row("second-own-event") < row("first-own-event"), "{screen}");
    s.term.send("\x1b");
    s.term.expect_gone("events(crashloop)");
}

#[test]
fn broken_config_is_flashed_and_listed_with_its_position() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write(
            &home.join("config/k9rs/config.yaml"),
            "k9s:\n  ui:\n    bogusKnob: true\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("1 config warning");
    command(&mut s.term, "warnings");
    let screen = s.term.expect("bogusKnob");
    assert!(screen.contains("MESSAGE"), "{screen}");
    assert!(screen.contains(" 3 "), "line number: {screen}");
}

#[test]
fn forbidden_cluster_wide_listing_falls_back_to_known_namespaces() {
    let opts = Options {
        deny: vec!["list:pods:@cluster".into(), "watch:pods:@cluster".into()],
        ..Options::default()
    };
    let Some(s) = Session::start(opts, &["-A"]) else {
        return;
    };
    s.term.expect("limited by RBAC");
    s.term.expect("crashloop");
}

#[test]
fn a_changed_role_binding_lifts_the_rbac_limit_of_an_open_table() {
    let opts = Options {
        deny: vec!["list:pods:@cluster".into(), "watch:pods:@cluster".into()],
        ..Options::default()
    };
    let Some(s) = Session::start(opts, &["-A"]) else {
        return;
    };
    s.term.expect("limited by RBAC");
    s.term.expect("crashloop");
    // The user is granted the cluster-wide list: a binding appears.
    s.api.set_deny(&[]);
    let store = s.api.store();
    let res = store
        .find("rbac.authorization.k8s.io", "v1", "clusterrolebindings")
        .expect("known resource");
    let binding = serde_json::json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
        "metadata": {"name": "grant"},
        "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole",
                    "name": "view"},
    });
    store.create(&res, None, binding).expect("create");
    s.term.expect("your permissions changed");
    s.term.expect_gone("limited by RBAC");
    // Pods of other namespaces are listed now.
    s.term.expect("kube-system");
}

#[test]
fn read_only_can_be_switched_on_and_off_with_a_confirmation() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    command(&mut s.term, "readonly on");
    s.term.expect("[read-only]");
    s.term.send("\x04"); // ctrl-d
    s.term.expect("read-only mode: Delete is disabled");
    command(&mut s.term, "readonly off");
    s.term.expect("Turn read-only mode off?");
    s.term.send("y");
    s.term.expect_gone("[read-only]");
}

#[test]
fn a_read_only_context_cannot_be_unlocked() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write(
            &home.join(format!(
                "config/k9rs/clusters/k9rs-fake/{CONTEXT}/config.yaml"
            )),
            "k9s:\n  readOnly: true\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("[read-only]");
    s.term.expect("crashloop");
    command(&mut s.term, "readonly off");
    s.term.expect("cannot be switched off here");
    assert!(s.term.screen().contains("[read-only]"));
}

#[test]
fn kubeconfig_changes_are_picked_up_without_leaving_the_view() {
    let Some(bin) = k9rs_binary() else { return };
    let api = FakeApi::start_blocking(Options::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let kc = dir.path().join("kubeconfig");
    api.write_kubeconfig(&kc).unwrap();
    let mut term = Term::spawn(&bin, &kc, &[]);
    term.expect("crashloop");

    // A rewritten token: the client is rebuilt under the open view.
    write(
        &kc,
        &kubeconfig_for(&api.url()).replace("fake-token", "rotated"),
    );
    term.expect("credentials reloaded");
    assert!(term.screen().contains("crashloop"));
    let pods = api.store().find("", "v1", "pods").unwrap();
    api.store()
        .create(
            &pods,
            Some("default"),
            json!({"metadata": {"name": "rotated-pod"},
                   "spec": {"containers": [{"name": "c", "image": "busybox"}]}}),
        )
        .unwrap();
    term.expect("rotated-pod");

    // A new context shows up in `:ctx`.
    command(&mut term, "ctx");
    term.expect("SERVER");
    let more = format!(
        "{}- name: brand-new-context\n  context:\n    cluster: k9rs-fake\n    user: fake\n",
        kubeconfig_for(&api.url()).replace("fake-token", "rotated")
    );
    write(&kc, &more);
    term.expect("brand-new-context");
}

#[test]
fn a_credential_plugin_that_prompts_gets_the_terminal() {
    let Some(bin) = k9rs_binary() else { return };
    let api = FakeApi::start_blocking(Options::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("plugin.sh");
    // Like `aws eks get-token` with MFA: cached after one successful prompt.
    write(
        &script,
        r#"cache="$(dirname "$0")/cache"
if [ ! -f "$cache" ]; then
  printf 'Enter MFA code: ' >&2
  read -r code || exit 1
  [ "$code" = 123456 ] || exit 1
  : > "$cache"
fi
echo '{"apiVersion":"client.authentication.k8s.io/v1beta1","kind":"ExecCredential","status":{"token":"t"}}'
"#,
    );
    let exec = format!(
        "    exec:\n      apiVersion: client.authentication.k8s.io/v1beta1\n      command: sh\n      args: ['{}']\n      interactiveMode: IfAvailable\n",
        script.display()
    );
    let kc = dir.path().join("kubeconfig");
    write(
        &kc,
        &kubeconfig_for(&api.url()).replace("    token: fake-token\n", &exec),
    );
    let mut term = Term::spawn(&bin, &kc, &[]);
    term.expect("Enter MFA code:");
    term.send("123456\r");
    term.expect("crashloop");
}
