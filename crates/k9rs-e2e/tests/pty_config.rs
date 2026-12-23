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
