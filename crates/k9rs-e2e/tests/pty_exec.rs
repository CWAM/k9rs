//! Shell, attach, node shell and port-forward, through the real binary in a
//! pseudo-terminal against the fake API's WebSocket endpoints.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use k9rs_e2e::pty::{Session, WAIT, fail};
use k9rs_fakeapi::{Options, SHELL_PROMPT};

/// Narrow the pods table to the one pod whose name contains `what`.
fn only(s: &mut Session, what: &str, gone: &str) {
    s.term.send(&format!("/{what}\r"));
    s.term.expect_gone(gone);
}

fn last_stream(s: &Session) -> String {
    s.api.stream_requests().last().cloned().unwrap_or_default()
}

#[test]
fn s_opens_a_shell_and_exit_returns_to_an_intact_table() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    only(&mut s, "abcde", "crashloop");
    s.term.send("s");
    let screen = s.term.expect(SHELL_PROMPT.trim_end());
    assert!(screen.contains("<<k9rs-shell>>"), "{screen}");
    assert!(!s.term.in_alt_screen(), "the TUI should be suspended");
    s.term.send("echo hi\r");
    // Echoed by the fake, after the prompt.
    s.term.expect("fake$ echo hi");
    s.term.send("exit\r");
    let screen = s
        .term
        .expect("shell default/web-7d9f8b6c5-abcde:nginx exited");
    assert!(screen.contains("READY"), "{screen}");
    assert!(s.term.in_alt_screen(), "the TUI should be back");
    let uri = last_stream(&s);
    for want in ["/exec?", "container=nginx", "command=sh", "tty=true"] {
        assert!(uri.contains(want), "{want} not in {uri}");
    }
    // Nothing was left reading stdin: the next keys all arrive.
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
}

#[test]
fn a_container_is_picked_and_a_failing_exit_status_is_shown() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    only(&mut s, "fghij", "crashloop");
    s.term.send("s");
    s.term.expect("> nginx");
    s.term.send("j\r");
    s.term.expect(SHELL_PROMPT.trim_end());
    s.term.send("exit 3\r");
    s.term.expect(":sidecar exited with status 3");
}

#[test]
fn a_attaches_from_the_container_view_and_the_chord_detaches() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    only(&mut s, "abcde", "crashloop");
    s.term.send("\r");
    s.term.expect("nginx:1.27");
    s.term.send("a");
    s.term.expect("detach: ctrl-p ctrl-q");
    s.term.expect(SHELL_PROMPT.trim_end());
    s.term.send("\x10\x11");
    s.term.expect("detached");
    assert!(s.term.in_alt_screen());
    assert!(last_stream(&s).contains("/attach?"), "{}", last_stream(&s));
}

/// The local port on the `:pf` row of the forward to port 80.
fn local_port(screen: &str) -> Option<u16> {
    screen
        .split_whitespace()
        .find_map(|w| w.strip_suffix(":80")?.parse().ok())
}

fn echo(port: u16, what: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut c = TcpStream::connect(("127.0.0.1", port))?;
    c.set_read_timeout(Some(WAIT))?;
    c.write_all(what)?;
    let mut got = vec![0; what.len()];
    c.read_exact(&mut got)?;
    Ok(got)
}

#[test]
fn shift_f_forwards_pf_lists_it_and_ctrl_d_stops_it() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    only(&mut s, "abcde", "crashloop");
    // shift-f
    s.term.send("F");
    s.term.expect("Local port");
    // Port, address, then the local port: replace "80" by 0 (pick a free one).
    s.term.send("\r\r\x7f\x7f0\r\r");
    s.term.expect("forwarding localhost:");
    s.term.expect("●");

    s.term.send(":pf\r");
    let screen = s.term.expect("pod/web-7d9f8b6c5-abcde");
    for want in ["CONTAINER", "nginx", "Active", "CONNS"] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
    let Some(port) = local_port(&screen) else {
        fail("no local port", &screen)
    };
    assert_eq!(echo(port, b"ping").expect("echo"), b"ping");
    assert!(last_stream(&s).contains("/portforward?"));

    s.term.send("\x04");
    s.term.expect("Stop port-forward");
    s.term.send("y");
    s.term.expect("stopped 1 port-forward(s)");
    s.term.expect_gone("pod/web-7d9f8b6c5-abcde 80");
    let end = Instant::now() + WAIT;
    while TcpStream::connect(("127.0.0.1", port)).is_ok() {
        assert!(Instant::now() < end, "port {port} still listening");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn legacy_exec_runs_kubectl_with_the_same_target() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(mut s) = Session::start_with(Options::default(), &["--legacy-exec"], |home| {
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let kubectl = bin.join("kubectl");
        std::fs::write(&kubectl, "#!/bin/sh\necho \"KUBECTL $*\"\nread _\n").expect("script");
        std::fs::set_permissions(&kubectl, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        vec![("PATH".into(), path)]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    only(&mut s, "abcde", "crashloop");
    s.term.send("s");
    let screen = s.term.expect("KUBECTL --context k9rs-fake");
    assert!(
        screen.contains("exec -it -n default web-7d9f8b6c5-abcde -c nginx"),
        "{screen}"
    );
    s.term.send("\r");
    s.term.expect(":nginx exited");
    assert!(s.api.stream_requests().is_empty());
}

#[test]
fn node_shell_is_off_by_default() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":nodes\r");
    s.term.expect("k9rs-worker");
    s.term.send("s");
    s.term.expect("node shell is disabled");
    assert!(s.api.stream_requests().is_empty());
}

#[test]
fn an_enabled_node_shell_creates_a_pod_and_removes_it() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs/contexts/k9rs-fake/k9rs-fake");
        std::fs::create_dir_all(&dir).expect("context dir");
        std::fs::write(
            dir.join("config.yaml"),
            "k9s:\n  featureGates:\n    nodeShell: true\n",
        )
        .expect("context config");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":nodes\r");
    s.term.expect("k9rs-worker");
    only(&mut s, "k9rs-worker", "control-plane");
    s.term.send("s");
    s.term.expect("privileged pod");
    s.term.send("k9rs-worker\r");
    s.term.expect(SHELL_PROMPT.trim_end());
    assert!(last_stream(&s).contains("/pods/k9rs-shell-"));
    s.term.send("exit\r");
    s.term.expect("exited");
    let end = Instant::now() + WAIT;
    let shell_pods = || {
        let (_, pods) = s.api.store().list("", "pods", Some("default"));
        pods.iter()
            .filter(|p| {
                p["metadata"]["name"]
                    .as_str()
                    .is_some_and(|n| n.starts_with("k9rs-shell-"))
            })
            .count()
    };
    while shell_pods() > 0 {
        assert!(Instant::now() < end, "the node shell pod was not deleted");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// k9rs with the node shell enabled, on the nodes table, narrowed to the worker.
fn on_worker() -> Option<Session> {
    let mut s = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs/contexts/k9rs-fake/k9rs-fake");
        std::fs::create_dir_all(&dir).expect("context dir");
        std::fs::write(
            dir.join("config.yaml"),
            "k9s:\n  featureGates:\n    nodeShell: true\n",
        )
        .expect("context config");
        Vec::new()
    })?;
    s.term.expect("crashloop");
    s.term.send(":nodes\r");
    s.term.expect("k9rs-worker");
    only(&mut s, "k9rs-worker", "control-plane");
    Some(s)
}

fn node_pods(s: &Session, prefix: &str) -> Vec<serde_json::Value> {
    let (_, pods) = s.api.store().list("", "pods", Some("default"));
    pods.into_iter()
        .filter(|p| {
            p["metadata"]["name"]
                .as_str()
                .is_some_and(|n| n.starts_with(prefix))
        })
        .collect()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn shift_d_on_a_node_debugs_it_and_removes_the_pod() {
    let Some(mut s) = on_worker() else {
        return;
    };
    s.term.send("D");
    s.term.expect("at /host");
    s.term.send("k9rs-worker\r");
    s.term.expect(SHELL_PROMPT.trim_end());
    assert!(
        last_stream(&s).contains("/pods/k9rs-debug-"),
        "{}",
        last_stream(&s)
    );
    assert!(last_stream(&s).contains("/attach?"), "{}", last_stream(&s));
    let pods = node_pods(&s, "k9rs-debug-");
    assert_eq!(pods[0]["spec"]["hostPID"], true, "{pods:?}");
    assert_eq!(pods[0]["spec"]["hostIPC"], true);
    assert_eq!(pods[0]["spec"]["nodeName"], "k9rs-worker");
    assert!(pods[0]["spec"]["activeDeadlineSeconds"].is_u64());
    s.term.send("exit\r");
    until("the debug pod to go", || {
        node_pods(&s, "k9rs-debug-").is_empty()
    });
}

#[test]
fn sigterm_during_a_node_shell_deletes_its_pod() {
    let Some(mut s) = on_worker() else {
        return;
    };
    s.term.send("s");
    s.term.expect("privileged pod");
    s.term.send("k9rs-worker\r");
    s.term.expect(SHELL_PROMPT.trim_end());
    assert_eq!(node_pods(&s, "k9rs-shell-").len(), 1);
    let pid = s.term.pid().expect("pid").to_string();
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("kill");
    assert!(killed.success());
    assert_eq!(s.term.wait_exit(WAIT), Some(128 + 15));
    until("the shell pod to go", || {
        node_pods(&s, "k9rs-shell-").is_empty()
    });
}

/// Connect to a context whose credential plugin runs `script`, press ctrl-c at
/// its prompt and check that k9rs is back and usable.
fn ctrl_c_at_the_prompt_of(script: &str) {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let text = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    let user = format!(
        "users:\n- name: asks\n  user:\n    exec:\n      apiVersion: client.authentication.k8s.io/v1\n      \
         command: sh\n      args: [\"-c\", \"{script}\"]\n      interactiveMode: Always\n"
    );
    let text = text.replace("users:\n", &user).replace(
        "contexts:\n",
        "contexts:\n- name: locked\n  context:\n    cluster: k9rs-fake\n    user: asks\n",
    );
    std::fs::write(s.kubeconfig(), text).expect("write kubeconfig");
    // The file is noticed after a short quiet period.
    std::thread::sleep(Duration::from_secs(2));
    s.term.send(":ctx locked\r");
    s.term.expect("ENTER-TOKEN");
    s.term.send("\x03");
    s.term.expect("plugin failed");
    // Still running and usable.
    s.term.send(":ctx k9rs-fake\r");
    s.term.expect("crashloop");
}

#[test]
fn ctrl_c_at_a_credential_prompt_ends_the_plugin_not_k9rs() {
    ctrl_c_at_the_prompt_of("echo ENTER-TOKEN >&2; read x");
}

/// The plugin, and what it started, ignore ctrl-c: k9rs ends them.
#[test]
fn ctrl_c_ends_a_credential_plugin_that_ignores_it() {
    ctrl_c_at_the_prompt_of("trap '' INT; echo ENTER-TOKEN >&2; sleep 60; true");
}

#[test]
fn ctrl_c_in_a_foreground_plugin_returns_to_k9rs() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let dir = home.join("config/k9rs");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("plugins.yaml"),
            "plugins:\n  wait:\n    shortCut: Ctrl-T\n    description: waits\n    \
             scopes: [pods]\n    command: sh\n    args: [-c, \"echo WAITING; sleep 60\"]\n",
        )
        .expect("plugins");
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send("\x14"); // ctrl-t
    s.term.expect("WAITING");
    s.term.send("\x03");
    s.term.expect("Press Enter to return");
    s.term.send("\r");
    // Back on the table, and still taking keys.
    s.term.expect("crashloop");
    s.term.send(":svc\r");
    s.term.expect("services(default)");
}
