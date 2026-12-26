//! Port-forward flows through the real binary against the fake API.
#![cfg(unix)]

use crate::util::{local_port, wait_until};
use std::io::{Read, Write};
use std::net::TcpStream;

use k9rs_e2e::pty::{Session, WAIT, fail};
use k9rs_fakeapi::Options;
use serde_json::json;

/// k9s' marker of an object with an active forward.
const MARK: &str = "Ⓕ";
const ESC: &str = "\x1b";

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
    s.term.send("F"); // shift-f
    s.term.expect("Local port");
    // Port, address, then the local port: replace "80" by 0 (pick a free one).
    s.term.send("\r\r\x7f\x7f0\r\r");
    s.term.expect("forwarding localhost:");
}

/// Send bytes through the forward shown on screen and read them back.
fn echo(screen: &str) -> u16 {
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
    port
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

/// ctrl-d on the selected `:pf` row.
fn stop_forward(s: &mut Session) {
    s.term.send("\x04");
    s.term.expect("Stop port-forward");
    s.term.send("y");
    s.term.expect("stopped 1 port-forward(s)");
}

#[test]
fn a_pod_forward_is_marked_listed_survives_a_resize_and_stops() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
    // Narrow enough a column shortens the name: match its stable part.
    expect_marked(&s, "web-7d9f8b6", false);
    forward(&mut s);
    s.term.expect("●");
    expect_marked(&s, "web-7d9f8b6", true);
    // k9s' `f`: the forwards, from a row that has one.
    s.term.send("f");
    s.term.expect("CONNS");
    s.term.send(ESC);
    s.term.expect_gone("CONNS");
    // Its container list marks the forwarded container.
    s.term.send("\r");
    expect_marked(&s, "nginx:1.27", true);
    s.term.send(":pf\r");
    let screen = expect_row(&s, "pod/web-7d9f8b6c5-abcde");
    for want in ["CONTAINER", "nginx", "CONNS"] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
    let port = echo(&screen);
    let streams = s.api.stream_requests();
    assert!(
        streams.iter().any(|u| u.contains("/portforward?")),
        "{streams:?}"
    );
    for (rows, cols) in [(15, 70), (50, 200)] {
        s.term.resize(rows, cols);
        // A narrow table shortens the name.
        let screen = expect_row(&s, "pod/web-7d9");
        assert!(screen.lines().count() <= usize::from(rows), "{screen}");
        echo(&screen);
    }

    stop_forward(&mut s);
    s.term.expect_gone("pod/web-7d9f8b6c5-abcde 80");
    wait_until("the port to close", || {
        TcpStream::connect(("127.0.0.1", port)).is_err()
    });
    s.term.send(":pods\r");
    expect_marked(&s, "web-7d9f8b6", false);
}

#[test]
fn service_and_deployment_forwards_reach_a_ready_pod_behind_them() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":svc\r");
    s.term.expect("10.96.12.34");
    forward(&mut s);
    expect_marked(&s, "10.96.12.34", true);
    s.term.send(":pf\r");
    echo(&expect_row(&s, "svc/web"));
    // The pod behind the service is marked too.
    s.term.send(":pods\r");
    expect_marked(&s, "10.244.10.11", true);
    s.term.send(":pf\r");
    expect_row(&s, "svc/web");
    stop_forward(&mut s);
    s.term.expect_gone("svc/web");

    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("/web\r");
    s.term.expect("deployments(default)[1] /web");
    forward(&mut s);
    s.term.send(":pf\r");
    let screen = expect_row(&s, "deployment/web");
    assert!(screen.contains("nginx"), "{screen}");
    echo(&screen);
    s.term.send(":pods\r");
    expect_marked(&s, "10.244.10.11", true);
    // It moves to another pod when its pod goes.
    let store = s.api.store();
    let pods = store.find("", "v1", "pods").expect("pods");
    store
        .delete(&pods, Some("default"), "web-7d9f8b6c5-abcde")
        .expect("delete");
    expect_marked(&s, "10.244.203.40", true);
    s.term.send(":pf\r");
    echo(&expect_row(&s, "deployment/web"));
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

#[test]
fn port_annotations_and_the_dialog_choose_the_ports() {
    let Some(mut s) = Session::start(Options::default(), &[]) else {
        return;
    };
    let auto = json!({"k9scli.io/auto-port-forwards": "app::0:http,app::0:9090"});
    annotated(&s, "zz-auto", &auto);
    annotated(&s, "zz-behind", &auto);
    annotated(&s, "zz-multi", &json!({}));
    annotated(
        &s,
        "zz-pre",
        &json!({"k9scli.io/port-forwards": "app::0:9090"}),
    );
    // Only port 80 (named http) of the pod is a port of the second service.
    for (name, ports) in [
        (
            "zz-all",
            json!([{"port": 8000, "targetPort": "http"}, {"port": 9090}]),
        ),
        ("zz-some", json!([{"port": 8000, "targetPort": 80}])),
    ] {
        s.api
            .store()
            .seed(json!({
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": {"name": name, "namespace": "default"},
                "spec": {"selector": {"app": "zz-behind"}, "ports": ports},
            }))
            .expect("service");
    }
    s.term.expect("crashloop");

    // Auto forwards start on shift-f without a dialog.
    s.term.send("/zz-auto\r");
    s.term.expect_gone("crashloop");
    s.term.send("F");
    s.term.expect("forwarding localhost:");
    s.term.send(":pf\r");
    let screen = expect_row(&s, "pod/zz-auto");
    assert!(screen.contains(":9090"), "{screen}");
    echo(&screen);

    // Annotated ports are preselected in the dialog.
    s.term.send(":pods /zz-pre\r");
    s.term.expect("pods(default)[1] /zz-pre");
    s.term.send("F");
    let screen = s.term.expect("Local port");
    assert!(screen.contains("app:9090"), "{screen}");
    s.term.send("\r\r\r\r");
    s.term.expect("zz-pre:9090");

    // The dialog forwards several ports at once.
    s.term.send(":pods /zz-multi\r");
    s.term.expect("pods(default)[1] /zz-multi");
    s.term.send("F");
    s.term.expect("Also forward");
    // Port "app/http:80" on a free port, and the other one too.
    s.term.send("\t\t\x7f\x7f0\t0:9090\r");
    s.term.expect("to pod/default/zz-multi");
    s.term.send(":pf\r");
    s.term
        .wait_until(WAIT, |t| {
            [":80", ":9090"].iter().all(|port| {
                t.lines()
                    .any(|l| l.contains("pod/zz-multi") && l.contains(port))
            })
        })
        .expect("both ports");

    // A service takes the annotations of the pod behind it.
    s.term.send(":svc /zz-all\r");
    s.term.expect("services(default)[1] /zz-all");
    s.term.send("F");
    s.term.expect("-> 8000, ");
    s.term.send(":pf\r");
    let screen = expect_row(&s, "svc/zz-all");
    assert!(screen.contains(":9090"), "{screen}");
    s.term.send(ESC);
    s.term.expect_gone("CONNS");
    // A port the service does not serve sends both forwards to the pod.
    s.term.send(":svc /zz-some\r");
    s.term.expect("services(default)[1] /zz-some");
    s.term.send("F");
    s.term.expect("to pod/default/zz-behind");
}

#[test]
fn saved_forwards_are_restored_on_start_with_their_container() {
    let config = "k9rs:\n  restore_port_forwards: true\n";
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        crate::util::write_config(home, "config.yaml", config);
        let state = home.join("state/k9rs");
        std::fs::create_dir_all(&state).expect("state dir");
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
