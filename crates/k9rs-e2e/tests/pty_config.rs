//! PTY tests of the k9s settings read from the config files.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;

use k9rs_e2e::pty::{Session, Term, k9rs_binary};
use k9rs_fakeapi::{FakeApi, Options, kubeconfig_for};

/// Write `text` to `rel` under the k9rs config dir of the temporary home.
fn write_config(home: &Path, rel: &str, text: &str) {
    let path = home.join("config/k9rs").join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write config");
}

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

/// Position of the first line containing `needle`.
fn line_of(screen: &str, needle: &str) -> usize {
    screen
        .lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no {needle:?} in\n{screen}"))
}

#[test]
fn views_yaml_sort_column_orders_the_view() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(
            home,
            "views.yaml",
            "views:\n  v1/namespaces:\n    sortColumn: NAME:desc\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":ns\r");
    s.term.expect_gone("crashloop");
    let screen = s.term.expect("kube-system");
    assert!(
        line_of(&screen, "│kube-system") < line_of(&screen, "│demo"),
        "{screen}"
    );
}

#[test]
fn the_files_of_a_context_apply_to_it_alone() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(
            home,
            "clusters/k9rs-fake/k9rs-fake/aliases.yaml",
            "aliases:\n  zz: apps/v1/deployments\n",
        );
        write_config(
            home,
            "clusters/k9rs-fake/k9rs-fake/hotkeys.yaml",
            "hotKeys:\n  dep:\n    shortCut: Shift-1\n    command: zz\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send("!");
    s.term.expect("deployments(default)");
    // The other context has neither.
    s.term.send(":ctx k9rs-fake-system\r");
    s.term.expect("Context: k9rs-fake-system");
    s.term.send(":zz\r");
    s.term.expect("unknown resource");
}

/// k9rs on the default fake cluster with these files in its config dir.
fn start_with_files(files: &'static [(&'static str, &'static str)]) -> Option<Session> {
    let session = Session::start_with(Options::default(), &[], |home| {
        for (rel, text) in files {
            write_config(home, rel, text);
        }
        Vec::new()
    })?;
    session.term.expect("crashloop");
    Some(session)
}

#[test]
fn ui_settings_shape_the_screen() {
    let Some(mut s) = start_with_files(&[(
        "config.yaml",
        "k9s:\n  ui:\n    crumbsless: true\n    logo: MYLOGO\n    useFullGVRTitle: true\n    \
         defaultsToFullScreen: true\n",
    )]) else {
        return;
    };
    let screen = s.term.expect("v1/pods(default)");
    assert!(screen.contains("MYLOGO"), "{screen}");
    assert!(
        !screen.contains(" pods(default) "),
        "crumbs shown:\n{screen}"
    );
    s.term.send("y");
    s.term.expect("apiVersion");
    s.term.expect_gone("MYLOGO");
    s.term.send("\x1b");
    s.term.expect("MYLOGO");
}

#[test]
fn ctrl_c_can_be_switched_off() {
    let Some(mut s) = start_with_files(&[("config.yaml", "k9s:\n  noExitOnCtrlC: true\n")]) else {
        return;
    };
    s.term.send("\x03");
    s.term.send(":deploy\r");
    s.term.expect("deployments(default)");
    s.term.send(":q\r");
    assert_eq!(s.term.wait_exit(k9rs_e2e::pty::WAIT), Some(0));
}

#[test]
fn saved_logs_go_to_the_screen_dump_dir() {
    let dumps = tempfile::tempdir().expect("tempdir");
    let dir = dumps.path().display().to_string();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(
            home,
            "config.yaml",
            &format!("k9s:\n  screenDumpDir: {dir}\n"),
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send("l");
    s.term.expect("logs default/");
    s.term.send("s");
    s.term.expect("saved ");
    let context = dumps.path().join("k9rs-fake/k9rs-fake");
    assert_eq!(std::fs::read_dir(context).expect("dump dir").count(), 1);
}

#[test]
fn the_last_view_of_a_context_opens_again() {
    let Some(s) = Session::start_with(Options::default(), &[], |home| {
        let state = home.join("state/k9rs");
        std::fs::create_dir_all(&state).expect("mkdir");
        std::fs::write(
            state.join("state.yaml"),
            "contexts:\n  k9rs-fake/k9rs-fake:\n    view: deploy\n",
        )
        .expect("state");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("deployments(default)");
}

#[test]
fn a_reactive_config_is_read_again() {
    let mut aliases = None;
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(home, "config.yaml", "k9s:\n  ui:\n    reactive: true\n");
        aliases = Some(home.join("config/k9rs/aliases.yaml"));
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    std::fs::write(
        aliases.expect("path"),
        "aliases:\n  zz: apps/v1/deployments\n",
    )
    .expect("aliases");
    s.term.expect("configuration reloaded");
    s.term.send(":zz\r");
    s.term.expect("deployments(default)");
}

#[test]
fn a_live_view_follows_the_object() {
    let Some(mut s) = start_with_files(&[("config.yaml", "k9s:\n  liveViewAutoRefresh: true\n")])
    else {
        return;
    };
    s.term.send(":ns\r");
    s.term.expect("kube-system");
    s.term.send("/demo\r");
    s.term.expect("namespaces /demo");
    s.term.send("y");
    s.term.expect("apiVersion");
    let store = s.api.store();
    let namespaces = store.find("", "v1", "namespaces").expect("namespaces");
    store
        .update(&namespaces, None, "demo", |demo| {
            demo["metadata"]["labels"]["refreshed"] = "yes-indeed".into();
            Ok(())
        })
        .expect("update");
    s.term.expect("yes-indeed");
}

#[test]
fn read_only_can_be_overridden_and_debug_image_is_configured() {
    let Some(mut s) = start_with_files(&[(
        "config.yaml",
        "k9s:\n  readOnly: true\nk9rs:\n  allowReadOnlyOverride: true\n  debug:\n    \
         image: acme/tools:1\n",
    )]) else {
        return;
    };
    s.term.send(":readonly off\r");
    s.term.expect("Turn read-only mode off?");
    s.term.send("y");
    s.term.expect("read-only mode off");
    s.term.send("D");
    s.term.expect("acme/tools:1");
}

#[test]
fn unsupported_settings_are_listed_in_warnings() {
    let Some(mut s) = start_with_files(&[("config.yaml", "k9s:\n  maxConnRetry: 3\n")]) else {
        return;
    };
    s.term.expect("1 config warning");
    s.term.send(":warnings\r");
    s.term.expect("maxConnRetry is not supported");
    // Enter shows the line in the file.
    s.term.send("\r");
    s.term.expect("2 |   maxConnRetry: 3");
}

#[test]
fn the_context_config_names_the_first_view() {
    let Some(s) = Session::start_with(Options::default(), &[], |home| {
        write_config(
            home,
            "clusters/k9rs-fake/k9rs-fake/config.yaml",
            "k9s:\n  view:\n    active: deploy\n",
        );
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("deployments(default)");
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
    std::thread::sleep(std::time::Duration::from_secs(2));
    let pods = s
        .api
        .request_counts()
        .get("pods")
        .copied()
        .unwrap_or_default();
    assert_eq!((pods.list, pods.watch), (0, 0));
}

#[test]
fn a_reactive_config_reshapes_open_tables_and_rebinds_keys() {
    let mut dir = None;
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(home, "config.yaml", "k9s:\n  ui:\n    reactive: true\n");
        dir = Some(home.join("config/k9rs"));
        Vec::new()
    }) else {
        return;
    };
    let dir = dir.expect("home");
    s.term.expect("READY");
    // New columns for the table on screen.
    std::fs::write(
        dir.join("views.yaml"),
        "views:\n  v1/pods:\n    columns:\n    - NAME\n    - STATUS\n",
    )
    .expect("views");
    s.term.expect_gone("READY");
    s.term.expect("crashloop");
    // A new key for help, without a restart.
    std::fs::write(dir.join("keymap.yaml"), "global:\n  help: f5\n").expect("keymap");
    // Nothing on screen tells this reload from the one before.
    std::thread::sleep(std::time::Duration::from_secs(2));
    s.term.send("\x1b[15~");
    s.term.expect("help[");
    s.term.send("\x1b");
    s.term.expect_gone("help[");
    // `noExitOnCtrlC` takes hold too.
    std::fs::write(
        dir.join("config.yaml"),
        "k9s:\n  noExitOnCtrlC: true\n  ui:\n    reactive: true\n",
    )
    .expect("config");
    std::thread::sleep(std::time::Duration::from_secs(2));
    s.term.send("\x03");
    s.term.send(":ns\r");
    s.term.expect("kube-system");
}

#[test]
fn a_reactive_config_reshapes_an_open_mixed_table() {
    let mut dir = None;
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(home, "config.yaml", "k9s:\n  ui:\n    reactive: true\n");
        dir = Some(home.join("config/k9rs"));
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":pods,deploy\r");
    s.term.expect("KIND");
    s.term.expect("Running");
    // Pods without a STATUS column of their own have nothing to show there.
    std::fs::write(
        dir.expect("home").join("views.yaml"),
        "views:\n  v1/pods:\n    columns:\n    - NAME\n    - AGE\n",
    )
    .expect("views");
    s.term.expect_gone("Running");
    s.term.expect("crashloop");
}
