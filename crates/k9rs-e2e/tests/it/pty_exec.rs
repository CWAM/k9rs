//! Shell, attach, debug, node shell and ctrl-c, through the real binary in a
//! pseudo-terminal against the fake API's WebSocket endpoints.
#![cfg(unix)]

use crate::util::{editor, start, wait_until};
use std::time::Duration;

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::{Options, SHELL_PROMPT};

const ESC: &str = "\x1b";
const POD: &str = "web-7d9f8b6c5-abcde";

fn last_stream(s: &Session) -> String {
    s.api.stream_requests().last().cloned().unwrap_or_default()
}

/// Wait for the `n`th stream of the session and its prompt. The prompt of an
/// earlier shell is still on the main screen, so the text alone says nothing.
fn in_shell(s: &Session, n: usize) {
    wait_until("the stream", || s.api.stream_requests().len() == n);
    s.term
        .wait_until(WAIT, |sc| sc.contains(SHELL_PROMPT.trim_end()))
        .expect("the prompt");
}

#[test]
fn shell_attach_and_debug_a_pod_and_return_to_the_table() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    // The node shell is off by default.
    s.term.send(":nodes\r");
    s.term.expect("│k9rs-worker "); // the row, not only the header
    s.term.send("s");
    s.term.expect("node shell is disabled");
    let streams = s.api.stream_requests();
    assert!(streams.is_empty(), "{streams:?}");

    s.term.send(":pods /abcde\r");
    s.term.expect("pods(default)[1] /abcde");
    s.term.send("s");
    in_shell(&s, 1);
    let screen = s.term.screen();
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

    // Attach from the container view, and detach with the chord. Nothing was
    // left reading stdin, so the keys all arrive.
    s.term.send("\r");
    s.term.expect("nginx:1.27");
    s.term.send("a");
    s.term.expect("detach: ctrl-p ctrl-q");
    in_shell(&s, 2);
    s.term.send("\x10\x11");
    s.term.expect("detached");
    assert!(s.term.in_alt_screen());
    assert!(last_stream(&s).contains("/attach?"), "{}", last_stream(&s));
    s.term.send(ESC);
    s.term.expect_gone("nginx:1.27");

    // shift-d: a debug container, with the default image, target and profile.
    s.term.send("D");
    s.term.expect("Target container");
    s.term.send("\r\r\r");
    in_shell(&s, 3);
    s.term.expect("Container: debugger-");
    s.term.send("exit\r");
    s.term.expect_gone("Container: debugger-");
    s.term.expect("exited");
    let (_, pods) = s.api.store().list("", "pods", Some("default"));
    let pod = pods
        .iter()
        .find(|p| p["metadata"]["name"] == POD)
        .expect("pod");
    let c = &pod["spec"]["ephemeralContainers"][0];
    assert_eq!(c["image"], "busybox:1.37");
    assert_eq!(c["targetContainerName"], "nginx");
    let last = last_stream(&s);
    assert!(
        last.contains("/attach?") && last.contains("tty=true"),
        "{last}"
    );

    // A container is picked, and a failing exit status is shown.
    s.term.send(":pods /fghij\r");
    s.term.expect("pods(default)[1] /fghij");
    s.term.send("s");
    s.term.expect("> nginx");
    s.term.send("j\r");
    in_shell(&s, 4);
    s.term.send("exit 3\r");
    s.term.expect(":sidecar exited with status 3");
}

#[test]
fn legacy_exec_runs_kubectl_with_the_same_target() {
    let Some(mut s) = Session::start_with(Options::default(), &["--legacy-exec"], |home| {
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let script = editor(home, "echo \"KUBECTL $*\"\nread _\n");
        std::fs::rename(script, bin.join("kubectl")).expect("kubectl");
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
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
    s.term.send("s");
    let screen = s.term.expect("KUBECTL --context k9rs-fake");
    assert!(
        screen.contains("exec -it -n default web-7d9f8b6c5-abcde -c nginx"),
        "{screen}"
    );
    s.term.send("\r");
    s.term.expect(":nginx exited");
    let streams = s.api.stream_requests();
    assert!(streams.is_empty(), "{streams:?}");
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

#[test]
fn node_shell_and_debug_pods_are_removed_even_on_sigterm() {
    let config = "k9s:\n  featureGates:\n    nodeShell: true\n";
    let files = &[("contexts/k9rs-fake/k9rs-fake/config.yaml", config)];
    let Some(mut s) = start(Options::default(), files, &[]) else {
        return;
    };
    s.term.send(":nodes\r");
    s.term.expect("k9rs-worker");
    s.term.expect("│k9rs-worker ");
    s.term.send("/k9rs-worker\r");
    s.term.expect_gone("control-plane");

    s.term.send("s");
    s.term.expect("privileged pod");
    s.term.send("k9rs-worker\r");
    in_shell(&s, 1);
    assert!(last_stream(&s).contains("/pods/k9rs-shell-"));
    s.term.send("exit\r");
    s.term.expect("exited");
    wait_until("the node shell pod to go", || {
        node_pods(&s, "k9rs-shell-").is_empty()
    });

    // shift-d debugs the node.
    s.term.send("D");
    s.term.expect("at /host");
    s.term.send("k9rs-worker\r");
    in_shell(&s, 2);
    let last = last_stream(&s);
    assert!(last.contains("/pods/k9rs-debug-"), "{last}");
    assert!(last.contains("/attach?"), "{last}");
    let pods = node_pods(&s, "k9rs-debug-");
    assert_eq!(pods[0]["spec"]["hostPID"], true, "{pods:?}");
    assert_eq!(pods[0]["spec"]["hostIPC"], true);
    assert_eq!(pods[0]["spec"]["nodeName"], "k9rs-worker");
    assert!(pods[0]["spec"]["activeDeadlineSeconds"].is_u64());
    s.term.send("exit\r");
    wait_until("the debug pod to go", || {
        node_pods(&s, "k9rs-debug-").is_empty()
    });
    wait_until("the TUI to be back", || s.term.in_alt_screen());

    // A SIGTERM during a node shell still deletes its pod.
    s.term.send("s");
    s.term.expect("privileged pod");
    s.term.send("k9rs-worker\r");
    in_shell(&s, 3);
    assert_eq!(node_pods(&s, "k9rs-shell-").len(), 1);
    let pid = s.term.pid().expect("pid").to_string();
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("kill");
    assert!(killed.success());
    assert_eq!(s.term.wait_exit(WAIT), Some(128 + 15));
    wait_until("the shell pod to go", || {
        node_pods(&s, "k9rs-shell-").is_empty()
    });
}

/// A foreground plugin, a credential plugin at its prompt, and one that ignores
/// ctrl-c together with what it started (k9rs ends those).
#[test]
fn ctrl_c_ends_plugins_not_k9rs() {
    let plugins = "plugins:\n  wait:\n    shortCut: Ctrl-T\n    description: waits\n    \
        scopes: [pods]\n    command: sh\n    args: [-c, \"echo WAITING; sleep 60\"]\n";
    let Some(mut s) = start(Options::default(), &[("plugins.yaml", plugins)], &[]) else {
        return;
    };
    s.term.send("\x14"); // ctrl-t
    s.term.expect("WAITING");
    s.term.send("\x03");
    s.term.expect("Press Enter to return");
    s.term.send("\r");
    s.term.expect("crashloop");

    let prompts = [
        ("locked", "echo FIRST-TOKEN >&2; read x", "FIRST-TOKEN"),
        (
            "stubborn",
            "trap '' INT; echo SECOND-TOKEN >&2; sleep 60; true",
            "SECOND-TOKEN",
        ),
    ];
    let mut text = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    for (name, script, _) in prompts {
        let user = format!(
            "users:\n- name: {name}\n  user:\n    exec:\n      apiVersion: client.authentication.k8s.io/v1\n      \
             command: sh\n      args: [\"-c\", \"{script}\"]\n      interactiveMode: Always\n"
        );
        let context = format!(
            "contexts:\n- name: {name}\n  context:\n    cluster: k9rs-fake\n    user: {name}\n"
        );
        text = text
            .replace("users:\n", &user)
            .replace("contexts:\n", &context);
    }
    std::fs::write(s.kubeconfig(), text).expect("write kubeconfig");
    // The file is noticed after a short quiet period.
    std::thread::sleep(Duration::from_secs(2));
    for (name, _, prompt) in prompts {
        s.term.send(&format!(":ctx {name}\r"));
        s.term.expect(prompt);
        s.term.send("\x03");
        wait_until("the TUI to be back", || s.term.in_alt_screen());
        s.term.expect("plugin failed");
        // Still running and usable.
        s.term.send(":ctx k9rs-fake\r");
        s.term.expect("crashloop");
        s.term.send(":svc\r");
        s.term.expect("services(default)");
        s.term.send(":pods\r");
        s.term.expect("crashloop");
    }
}
