//! PTY tests of settings, read-only mode, the kubeconfig and config import.
#![cfg(unix)]

use crate::util::{start, write_config};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use k9rs_e2e::pty::{Session, Term, k9rs_binary};
use k9rs_fakeapi::{FakeApi, Options, kubeconfig_for};
use serde_json::json;

/// An HTTP `CONNECT` proxy that sends every tunnel to `target`.
fn connect_proxy(target: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            std::thread::spawn(move || tunnel(client, target));
        }
    });
    addr
}

fn tunnel(mut client: TcpStream, target: SocketAddr) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut byte = [0u8];
    while !head.ends_with(b"\r\n\r\n") {
        client.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    let mut server = TcpStream::connect(target)?;
    let (mut from_client, mut to_server) = (client.try_clone()?, server.try_clone()?);
    std::thread::spawn(move || std::io::copy(&mut from_client, &mut to_server));
    std::io::copy(&mut server, &mut client)?;
    Ok(())
}

#[test]
fn the_context_proxy_carries_the_cluster_traffic() {
    let Some(bin) = k9rs_binary() else { return };
    let api = FakeApi::start_blocking(Options::default()).expect("fake API");
    let proxy = connect_proxy(api.addr());
    let dir = tempfile::tempdir().expect("tempdir");
    let kubeconfig = dir.path().join("kubeconfig");
    // Only the proxy can reach this server.
    let text = kubeconfig_for("http://cluster.invalid:6443");
    std::fs::write(&kubeconfig, &text).expect("kubeconfig");
    let kc = k9rs_kube::Kubeconfigs::load(&[&kubeconfig]).expect("load");
    let context = kc.current_context().expect("context").to_owned();
    let cluster = kc.context(&context).expect("context").cluster;
    let term = Term::spawn_with(&bin, &kubeconfig, &[], |home| {
        write_config(
            home,
            &format!("clusters/{cluster}/{context}/config.yaml"),
            &format!("k9s:\n  proxy:\n    address: http://{proxy}\n"),
        );
        Vec::new()
    });
    term.expect("crashloop");
}

#[test]
fn the_files_of_a_context_apply_to_it_alone() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let dir = "clusters/k9rs-fake/k9rs-fake";
        write_config(
            home,
            &format!("{dir}/aliases.yaml"),
            "aliases:\n  zz: apps/v1/deployments\n",
        );
        write_config(
            home,
            &format!("{dir}/hotkeys.yaml"),
            "hotKeys:\n  dep:\n    shortCut: Shift-1\n    command: zz\n",
        );
        write_config(
            home,
            &format!("{dir}/config.yaml"),
            "k9s:\n  view:\n    active: deploy\n  namespace:\n    lockFavorites: true\n    \
             favorites: [demo, kube-system]\n",
        );
        Vec::new()
    }) else {
        return;
    };
    // The context names its first view and its favourite namespaces.
    s.term.expect("deployments(default)");
    s.term.expect("<1> demo <2> kube-system");
    s.term.send(":pods\r");
    s.term.expect("crashloop");
    s.term.send("!");
    // The crumbs already named deployments: wait for the pods to leave. A key
    // pressed while they are still shown is about them, not about what follows.
    s.term.expect_gone("crashloop");
    s.term.send("2");
    s.term.expect("NS: kube-system");
    // The other context has neither alias nor hot key. `:zz` is typed while
    // that context is still being reached: it waits for it, and so is looked
    // up with that context's aliases (it once said "not connected" and was lost).
    s.api.set_discovery_delay(Duration::from_secs(1));
    s.term.send(":ctx k9rs-fake-system\r");
    s.term.expect("Context: k9rs-fake-system");
    s.term.send(":zz\r");
    s.term.expect(":zz opens once connected");
    s.term.expect("unknown resource \"zz\"");
    s.api.set_discovery_delay(Duration::ZERO);
}

#[test]
fn pod_counting_can_be_disabled() {
    // Opening nodes first: no pods view has asked for pods.
    let Some(s) = Session::start_with(Options::default(), &["-c", "nodes"], |home| {
        write_config(home, "config.yaml", "k9s:\n  disablePodCounting: true\n");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("k9rs-worker");
    // The nodes view would otherwise watch every pod to count them.
    std::thread::sleep(Duration::from_secs(2));
    let pods = s
        .api
        .request_counts()
        .get("pods")
        .copied()
        .unwrap_or_default();
    assert_eq!((pods.list, pods.watch), (0, 0));
}

#[test]
fn read_only_toggles_with_a_confirmation_and_an_allowed_override() {
    let config = "k9s:\n  readOnly: true\nk9rs:\n  allowReadOnlyOverride: true\n  debug:\n    \
        image: acme/tools:1\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
        return;
    };
    s.term.expect("[read-only]");
    s.term.send(":deploy /web\r");
    s.term.expect("deployments(default)[1] /web");
    s.term.send("i");
    s.term.expect("read-only mode: Set image is disabled");
    assert!(!s.term.screen().contains("Set image of"));
    s.term.send(":readonly off\r");
    s.term.expect("Turn read-only mode off?");
    s.term.send("y");
    s.term.expect("read-only mode off");
    s.term.expect_gone("[read-only]");
    // The configured debug image is offered.
    s.term.send(":pods\r");
    s.term.expect("crashloop");
    s.term.send("D");
    s.term.expect("acme/tools:1");
    s.term.send("\x1b");
    s.term.expect_gone("acme/tools:1");
    s.term.send(":readonly on\r");
    s.term.expect("[read-only]");
    s.term.send("\x04"); // ctrl-d
    s.term.expect("read-only mode: Delete is disabled");
}

#[test]
fn read_only_from_the_flag_or_the_config_cannot_be_lifted() {
    // `--readonly` beats a context that allows writes, override or not.
    let Some(flag) = Session::start_with(Options::default(), &["--readonly"], |home| {
        write_config(
            home,
            "clusters/k9rs-fake/k9rs-fake/config.yaml",
            "k9s:\n  readOnly: false\n",
        );
        vec![("K9RS_ALLOW_READONLY_OVERRIDE".into(), "1".into())]
    }) else {
        return;
    };
    let global = &[("config.yaml", "k9s:\n  readOnly: true\n")];
    let context = &[(
        "clusters/k9rs-fake/k9rs-fake/config.yaml",
        "k9s:\n  readOnly: true\n",
    )];
    let (Some(global), Some(context)) = (
        start(Options::default(), global, &[]),
        start(Options::default(), context, &[]),
    ) else {
        return;
    };
    for (case, mut s, why) in [
        ("flag", flag, "started with --readonly"),
        ("global", global, "the configuration sets readOnly: true"),
        ("context", context, "cannot be switched off here"),
    ] {
        s.term.expect("[read-only]");
        s.term.expect("crashloop");
        s.term.send(":readonly off\r");
        s.term.expect(why);
        let screen = s.term.screen();
        assert!(screen.contains("[read-only]"), "{case}: {screen}");
        assert!(
            !screen.contains("Turn read-only mode off?"),
            "{case}: {screen}"
        );
    }
}

#[test]
fn a_reactive_config_is_read_again() {
    let mut dir = None;
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(home, "config.yaml", "k9s:\n  ui:\n    reactive: true\n");
        dir = Some(home.join("config/k9rs"));
        Vec::new()
    }) else {
        return;
    };
    let dir = dir.expect("home");
    let write = |file: &str, text: &str| std::fs::write(dir.join(file), text).expect("write");
    s.term.expect("crashloop");
    write("aliases.yaml", "aliases:\n  zz: apps/v1/deployments\n");
    s.term.expect("configuration reloaded");
    s.term.send(":zz\r");
    s.term.expect("deployments(default)");

    // New columns for the table on screen, of one kind and then of several.
    s.term.send(":pods\r");
    s.term.expect("READY");
    write(
        "views.yaml",
        "views:\n  v1/pods:\n    columns:\n    - NAME\n    - STATUS\n",
    );
    s.term.expect_gone("READY");
    s.term.expect("crashloop");
    s.term.send(":pods,deploy\r");
    s.term.expect("KIND");
    s.term.expect("Running");
    // Pods without a STATUS column of their own have nothing to show there.
    write(
        "views.yaml",
        "views:\n  v1/pods:\n    columns:\n    - NAME\n    - AGE\n",
    );
    s.term.expect_gone("Running");
    s.term.expect("crashloop");

    // A new key for help, without a restart. Nothing on screen tells this
    // reload from the one before.
    write("keymap.yaml", "global:\n  help: f5\n");
    std::thread::sleep(Duration::from_secs(2));
    s.term.send("\x1b[15~");
    s.term.expect("help[");
    s.term.send("\x1b");
    s.term.expect_gone("help[");
    // `noExitOnCtrlC` takes hold too.
    write(
        "config.yaml",
        "k9s:\n  noExitOnCtrlC: true\n  ui:\n    reactive: true\n",
    );
    std::thread::sleep(Duration::from_secs(2));
    s.term.send("\x03");
    s.term.send(":ns\r");
    s.term.expect("kube-system");
}

#[test]
fn broken_and_unsupported_settings_are_listed_in_warnings() {
    let config = "k9s:\n  maxConnRetry: 3\n  ui:\n    bogusKnob: true\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
        return;
    };
    s.term.expect("config warning");
    s.term.send(":warnings\r");
    s.term.expect("maxConnRetry is not supported");
    let screen = s.term.expect("bogusKnob");
    assert!(screen.contains("MESSAGE"), "{screen}");
    let line = screen.lines().find(|l| l.contains("bogusKnob"));
    assert!(line.is_some_and(|l| l.contains(" 4 ")), "{screen}");
    // Enter shows the line in the file.
    s.term.send("/maxConnRetry\r");
    s.term.expect_gone("bogusKnob");
    s.term.send("\r");
    s.term.expect("2 |   maxConnRetry: 3");
}

#[test]
fn context_sync_and_kubeconfig_changes_keep_the_view() {
    let config = "k9rs:\n  sync_kubectl_context: true\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
        return;
    };
    let read = |s: &Session| std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    let before = read(&s);
    s.term.send(":ctx k9rs-fake-system\r");
    s.term.expect("kubectl context is now k9rs-fake-system");
    assert_eq!(
        read(&s),
        before.replace(
            "current-context: k9rs-fake\n",
            "current-context: k9rs-fake-system\n"
        )
    );
    // Our own write must not reload the session.
    s.term.send(":pods default\r");
    s.term.expect("crashloop");
    // Well past the watcher's debounce.
    std::thread::sleep(Duration::from_secs(3));
    let output = s.term.output();
    for reaction in [
        "credentials reloaded",
        "contexts updated",
        "reconnected",
        "cannot be read",
    ] {
        assert!(
            !output.contains(reaction),
            "{reaction}\n{}",
            s.term.screen()
        );
    }

    // The watch is still on: a token rotated by someone else rebuilds the
    // client under the open view.
    let rotated = read(&s).replace("fake-token", "rotated");
    std::fs::write(s.kubeconfig(), &rotated).expect("write");
    s.term.expect("credentials reloaded");
    assert!(s.term.screen().contains("crashloop"));
    let pods = s.api.store().find("", "v1", "pods").expect("pods");
    s.api
        .store()
        .create(
            &pods,
            Some("default"),
            json!({"metadata": {"name": "rotated-pod"},
                   "spec": {"containers": [{"name": "c", "image": "busybox"}]}}),
        )
        .expect("create");
    s.term.expect("rotated-pod");

    // A new context shows up in `:ctx`.
    s.term.send(":ctx\r");
    s.term.expect("SERVER");
    let more = rotated.replace(
        "contexts:\n",
        "contexts:\n- name: brand-new-context\n  context:\n    cluster: k9rs-fake\n    user: fake\n",
    );
    std::fs::write(s.kubeconfig(), more).expect("write");
    s.term.expect("brand-new-context");
}

#[test]
fn a_context_that_never_answers_does_not_hold_up_keys() {
    let Some(mut s) = start(Options::default(), &[], &[]) else {
        return;
    };
    // Connections are queued and nothing ever answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let server = format!("http://{}", silent.local_addr().expect("address"));
    let kubeconfig = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    let more = kubeconfig
        .replace(
            "clusters:\n",
            &format!("clusters:\n- name: silent\n  cluster:\n    server: {server}\n"),
        )
        .replace(
            "contexts:\n",
            "contexts:\n- name: silent\n  context:\n    cluster: silent\n    user: fake\n",
        );
    std::fs::write(s.kubeconfig(), more).expect("write");
    s.term.expect("contexts updated");
    s.term.send(":ctx silent\r");
    s.term.expect("Connecting to silent");
    // Well within the ten seconds the connection may take: keys are handled.
    s.term.send(":ctx\r");
    s.term.expect("SERVER");
    // Switching again gives the silent one up.
    s.term.send(":ctx k9rs-fake\r");
    s.term.expect("crashloop");
    assert!(
        !s.term.output().contains("cannot connect"),
        "{}",
        s.term.screen()
    );
}

#[test]
fn a_credential_plugin_that_prompts_gets_the_terminal() {
    let Some(bin) = k9rs_binary() else { return };
    let api = FakeApi::start_blocking(Options::default()).expect("fake API");
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("plugin.sh");
    // Like `aws eks get-token` with MFA: cached after one successful prompt.
    std::fs::write(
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
    )
    .expect("script");
    let exec = format!(
        "    exec:\n      apiVersion: client.authentication.k8s.io/v1beta1\n      command: sh\n      args: ['{}']\n      interactiveMode: IfAvailable\n",
        script.display()
    );
    let kc = dir.path().join("kubeconfig");
    std::fs::write(
        &kc,
        kubeconfig_for(&api.url()).replace("    token: fake-token\n", &exec),
    )
    .expect("kubeconfig");
    let mut term = Term::spawn(&bin, &kc, &[]);
    term.expect("Enter MFA code:");
    term.send("123456\r");
    term.expect("crashloop");
}

#[test]
fn import_update_shows_changes_and_asks() {
    let Some(bin) = k9rs_binary() else {
        return;
    };
    let home = tempfile::tempdir().expect("tempdir");
    let source = home.path().join("config/k9s/aliases.yaml");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
    std::fs::write(&source, "aliases:\n  dd: apps/v1/deployments\n").expect("write");
    let run = |args: &[&str]| {
        let out = std::process::Command::new(&bin)
            .args(["config", "import"])
            .args(args)
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_STATE_HOME", home.path().join("state"))
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run k9rs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(&["--yes"]);
    std::fs::write(&source, "aliases:\n  zz: v1/pods\n").expect("write");
    let imported = home.path().join("config/k9rs/aliases.yaml");
    let read = || std::fs::read_to_string(&imported).expect("read");
    let asked = run(&["--update"]);
    assert!(asked.contains("Changed: aliases"), "{asked}");
    assert!(asked.contains("apply? [y/N]"), "{asked}");
    assert!(read().contains("dd"));
    run(&["--update", "--yes"]);
    assert!(read().contains("zz"));
}

/// No `--kubeconfig`, no `--no-import`: the first start and the precedence of
/// kubeconfigs, in one `HOME` that outlives the runs.
#[test]
fn first_start_and_kubeconfig_precedence() {
    let Some(bin) = k9rs_binary() else {
        return;
    };
    let api = FakeApi::start_blocking(Options::default()).expect("fake api");
    let home = tempfile::tempdir().expect("tempdir");
    let at = |p: &str| home.path().join(p);
    let write = |p: &str, text: &str| {
        std::fs::create_dir_all(at(p).parent().expect("parent")).expect("mkdir");
        std::fs::write(at(p), text).expect("write");
    };
    let named = |name: &str| {
        kubeconfig_for(&api.url())
            .replace("current-context: ", &format!("current-context: {name}\n# "))
            + &format!("- name: {name}\n  context:\n    cluster: k9rs-fake\n    user: fake\n")
    };
    write(".kube/config", &named("from-default"));
    let spawn = |extra: &[(&str, String)]| {
        Term::spawn_bare(&bin, &[] as &[&str], |_| {
            let mut vars = vec![
                ("HOME".to_owned(), home.path().display().to_string()),
                (
                    "XDG_CONFIG_HOME".to_owned(),
                    at("config").display().to_string(),
                ),
                (
                    "XDG_STATE_HOME".to_owned(),
                    at("state").display().to_string(),
                ),
            ];
            vars.extend(extra.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
            vars
        })
    };

    // Without k9s there is nothing to import, whatever the kubeconfigs.
    let term = spawn(&[]);
    term.expect("from-default");
    assert!(!term.screen().contains("Import your k9s"));
    drop(term);

    // With k9s it is offered once; skipping is remembered.
    write("config/k9s/aliases.yaml", "aliases: {}\n");
    let mut term = spawn(&[]);
    term.expect("Import your k9s setup");
    term.expect("$KUBECONFIG and --kubeconfig still take precedence");
    term.send("q");
    term.expect("from-default");
    drop(term);
    let term = spawn(&[]);
    term.expect("from-default");
    assert!(!term.screen().contains("Import your k9s"));
    drop(term);

    // The imported list is read; a broken extra file is only a warning...
    write("imported.yaml", &named("from-list"));
    write("old.yaml", "clusters: [");
    write(
        "config/k9rs/config.yaml",
        "k9rs:\n  kubeconfigs: [~/imported.yaml, ~/old.yaml]\n",
    );
    let mut term = spawn(&[]);
    term.expect("from-list");
    term.send(":warnings\r");
    term.expect("old.yaml");
    drop(term);

    // ...and `$KUBECONFIG` wins over the list.
    write("staging.yaml", &named("from-env"));
    let term = spawn(&[("KUBECONFIG", at("staging.yaml").display().to_string())]);
    term.expect("from-env");
}
