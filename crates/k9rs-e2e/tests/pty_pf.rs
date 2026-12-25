//! Port-forward flows through the real binary against the fake API.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpStream;

use k9rs_e2e::pty::{Session, WAIT, fail};
use k9rs_fakeapi::Options;
use serde_json::json;

/// k9s' marker of an object with an active forward.
const MARK: &str = "Ⓕ";

/// Is the screen row naming `what` marked?
fn marked(screen: &str, what: &str) -> bool {
    screen.lines().any(|l| l.contains(what) && l.contains(MARK))
}

fn expect_marked(s: &Session, what: &str, want: bool) {
    s.term
        .wait_until(WAIT, |t| t.contains(what) && marked(t, what) == want)
        .unwrap_or_else(|t| fail(&format!("{what} marked != {want}"), &t));
}

/// Open the dialog for the selected object and forward its (single) port to a
/// free local one.
fn forward(s: &mut Session) {
    s.term.send("F");
    s.term.expect("Local port");
    s.term.send("\r\r\x7f\x7f0\r\r");
    s.term.expect("forwarding localhost:");
}

#[test]
fn pods_and_containers_with_a_forward_are_marked_until_it_stops() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
    expect_marked(&s, "web-7d9f8b6c", false);
    forward(&mut s);
    expect_marked(&s, "web-7d9f8b6c", true);
    // Its container list marks the forwarded container.
    s.term.send("\r");
    expect_marked(&s, "nginx:1.27", true);
    s.term.send(":pf\r");
    s.term.expect("pod/web-7d9f8b6c5-abcde");
    s.term.send("\x04");
    s.term.expect("Stop port-forward");
    s.term.send("y");
    s.term.expect("stopped 1 port-forward(s)");
    s.term.send(":pods\r");
    expect_marked(&s, "web-7d9f8b6c", false);
}

/// The local port on the `:pf` row of the forward to port 80.
fn local_port(screen: &str) -> Option<u16> {
    screen
        .split_whitespace()
        .find_map(|w| w.strip_suffix(":80")?.parse().ok())
}

fn echo(screen: &str) {
    let Some(port) = local_port(screen) else {
        fail("no local port", screen)
    };
    let run = || -> std::io::Result<[u8; 4]> {
        let mut c = TcpStream::connect(("127.0.0.1", port))?;
        c.set_read_timeout(Some(WAIT))?;
        c.write_all(b"ping")?;
        let mut got = [0; 4];
        c.read_exact(&mut got)?;
        Ok(got)
    };
    assert_eq!(&run().expect("echo"), b"ping");
}

/// Wait for a `:pf` row naming `target` in state `Active`.
fn expect_row(s: &Session, target: &str) -> String {
    s.term
        .wait_until(WAIT, |t| {
            t.lines()
                .any(|l| l.contains(target) && l.contains("Active"))
        })
        .unwrap_or_else(|t| fail(&format!("no active forward {target}"), &t))
}

#[test]
fn a_service_forwards_to_a_ready_pod_behind_it() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":svc\r");
    s.term.expect("10.96.12.34");
    forward(&mut s);
    expect_marked(&s, "10.96.12.34", true);
    s.term.send(":pf\r");
    let screen = expect_row(&s, "svc/web");
    echo(&screen);
    // The pod behind the service is marked too.
    s.term.send(":pods\r");
    expect_marked(&s, "10.244.10.11", true);
}

#[test]
fn a_deployment_forward_moves_to_another_pod_when_its_pod_goes() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("/web\r");
    s.term.expect("deployments(default) /web");
    forward(&mut s);
    s.term.send(":pf\r");
    let screen = expect_row(&s, "deployment/web");
    assert!(screen.contains("nginx"), "{screen}");
    echo(&screen);
    s.term.send(":pods\r");
    expect_marked(&s, "10.244.10.11", true);
    let store = s.api.store();
    let pods = store.find("", "v1", "pods").expect("pods");
    store
        .delete(&pods, Some("default"), "web-7d9f8b6c5-abcde")
        .expect("delete");
    expect_marked(&s, "10.244.203.40", true);
    s.term.send(":pf\r");
    let screen = expect_row(&s, "deployment/web");
    echo(&screen);
}

/// A running, ready pod exposing ports 80 and 9090, with `annotations`.
fn annotated(s: &Session, name: &str, annotations: &serde_json::Value) {
    s.api
        .store()
        .seed(json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": name, "namespace": "default", "annotations": annotations,
                "labels": {"app": name}},
            "spec": {"containers": [{"name": "app", "image": "a", "ports": [
                {"containerPort": 80, "name": "http"},
                {"containerPort": 9090},
            ]}]},
            "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]},
        }))
        .expect("seed");
}

/// A session showing only the pod `name`, annotated with `key: value`.
fn with_annotated_pod(key: &str, value: &str) -> Option<Session> {
    let s = Session::start(Options::default(), &[])?;
    annotated(&s, "zz-annotated", &json!({key: value}));
    let mut s = s;
    s.term.expect("crashloop");
    s.term.send("/zz-annotated\r");
    s.term.expect_gone("crashloop");
    Some(s)
}

#[test]
fn auto_port_forwards_start_on_shift_f_without_a_dialog() {
    let Some(mut s) = with_annotated_pod("k9scli.io/auto-port-forwards", "app::0:http,app::0:9090")
    else {
        return;
    };
    s.term.send("F");
    s.term.expect("forwarding localhost:");
    s.term.send(":pf\r");
    let screen = expect_row(&s, "pod/zz-annotated");
    assert!(screen.contains(":9090"), "{screen}");
    echo(&screen);
}

#[test]
fn annotated_ports_are_preselected_in_the_dialog() {
    let Some(mut s) = with_annotated_pod("k9scli.io/port-forwards", "app::0:9090") else {
        return;
    };
    s.term.send("F");
    let screen = s.term.expect("Local port");
    assert!(screen.contains("app:9090"), "{screen}");
    s.term.send("\r\r\r\r");
    s.term.expect("zz-annotated:9090");
}

#[test]
fn saved_forwards_are_restored_on_start_with_their_container() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let config = home.join("config/k9rs");
        let state = home.join("state/k9rs");
        std::fs::create_dir_all(&config).expect("config dir");
        std::fs::create_dir_all(&state).expect("state dir");
        std::fs::write(
            config.join("config.yaml"),
            "k9rs:\n  restore_port_forwards: true\n",
        )
        .expect("config");
        // The second record is as an older version wrote it: no container.
        std::fs::write(
            state.join("state.yaml"),
            "contexts:\n  k9rs-fake/k9rs-fake:\n    port_forwards:\n\
             \x20   - {kind: pod, namespace: default, name: web-7d9f8b6c5-abcde, \
             container_port: 80, local_port: 0, container: nginx}\n\
             \x20   - {kind: service, namespace: default, name: web, container_port: 80}\n",
        )
        .expect("state");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("restored 2 port-forward(s)");
    expect_marked(&s, "10.244.10.11", true);
    s.term.send(":pf\r");
    let screen = expect_row(&s, "pod/web-7d9f8b6c5-abcde");
    assert!(
        screen
            .lines()
            .any(|l| l.contains("pod/web") && l.contains("nginx")),
        "{screen}"
    );
    expect_row(&s, "svc/web");
}

#[test]
fn a_service_takes_the_port_annotations_of_the_pod_behind_it() {
    let Some(mut s) = Session::start(Options::default(), &[]) else {
        return;
    };
    let store = s.api.store();
    annotated(
        &s,
        "zz-behind",
        &json!({"k9scli.io/auto-port-forwards": "app::0:http,app::0:9090"}),
    );
    // Only port 80 (named http) of the pod is a port of the second service.
    for (name, ports) in [
        (
            "zz-all",
            json!([{"port": 8000, "targetPort": "http"}, {"port": 9090}]),
        ),
        ("zz-some", json!([{"port": 8000, "targetPort": 80}])),
    ] {
        store
            .seed(json!({
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": {"name": name, "namespace": "default"},
                "spec": {"selector": {"app": "zz-behind"}, "ports": ports},
            }))
            .expect("service");
    }
    s.term.expect("crashloop");
    s.term.send(":svc\r");
    s.term.expect("10.96.12.34");
    s.term.send("/zz-all\r");
    s.term.expect_gone("10.96.12.34");
    s.term.send("F");
    s.term.expect("-> 8000, ");
    s.term.send(":pf\r");
    let screen = expect_row(&s, "svc/zz-all");
    assert!(screen.contains(":9090"), "{screen}");
    // A port the service does not serve sends both forwards to the pod.
    s.term.send(":svc\r");
    s.term.expect("zz-some");
    s.term.send("/zz-some\r");
    s.term.expect("services(default)[1] /zz-some");
    s.term.send("F");
    s.term.expect("to pod/default/zz-behind");
}

#[test]
fn the_dialog_forwards_several_ports_at_once() {
    let Some(mut s) = with_annotated_pod("note", "x") else {
        return;
    };
    s.term.send("F");
    s.term.expect("Also forward");
    // Port "app/http:80" on a free port, and the other one too.
    s.term.send("\t\t\x7f\x7f0\t0:9090\r");
    s.term.expect("to pod/default/zz-annotated");
    s.term.send(":pf\r");
    let screen = expect_row(&s, "pod/zz-annotated");
    assert!(
        screen.contains(":80") && screen.contains(":9090"),
        "{screen}"
    );
}

#[test]
fn a_resize_keeps_an_active_forward_and_redraws() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
    forward(&mut s);
    s.term.send(":pf\r");
    expect_row(&s, "pod/web-7d9f8b6c5-abcde");
    for (rows, cols) in [(15, 70), (50, 200)] {
        s.term.resize(rows, cols);
        // A narrow table shortens the name.
        let screen = expect_row(&s, "pod/web-7d9");
        assert!(screen.lines().count() <= usize::from(rows), "{screen}");
        echo(&screen);
    }
}
