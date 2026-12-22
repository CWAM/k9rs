//! Debug containers, file copy and create/apply through the real binary.
#![cfg(unix)]

use std::time::{Duration, Instant};

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::{Options, SHELL_PROMPT};

const POD: &str = "web-7d9f8b6c5-abcde";
const FS: &str = "default/web-7d9f8b6c5-abcde/nginx";

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn only_web(s: &mut Session) {
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
}

#[test]
fn shift_d_adds_a_debug_container_and_attaches() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    only_web(&mut s);
    s.term.send("D");
    s.term.expect("Target container");
    // Image, target, profile: the defaults.
    s.term.send("\r\r\r");
    let screen = s.term.expect(SHELL_PROMPT.trim_end());
    assert!(screen.contains("Container: debugger-"), "{screen}");
    s.term.send("exit\r");
    s.term.expect("exited");
    let (_, pods) = s.api.store().list("", "pods", Some("default"));
    let pod = pods
        .iter()
        .find(|p| p["metadata"]["name"] == POD)
        .expect("pod");
    let c = &pod["spec"]["ephemeralContainers"][0];
    assert_eq!(c["image"], "busybox:1.37");
    assert_eq!(c["targetContainerName"], "nginx");
    let last = s.api.stream_requests().pop().unwrap_or_default();
    assert!(
        last.contains("/attach?") && last.contains("tty=true"),
        "{last}"
    );
}

#[test]
fn files_are_copied_down_by_dialog_and_up_by_command() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    s.api
        .put_file(FS, "/tmp/hello.txt", &b"hello from the pod"[..]);
    only_web(&mut s);
    s.term.send("t");
    s.term.expect("Remote path");
    s.term.send("\r\r/tmp/hello.txt\r");
    // Replace the default "." by the destination.
    let down = tmp.path().join("down.txt");
    s.term.send(&format!("\x7f{}\r", down.display()));
    s.term.expect("copied 1 file(s)");
    assert_eq!(std::fs::read(&down).expect("copy"), b"hello from the pod");

    std::fs::write(&down, "and back again").expect("write");
    s.term
        .send(&format!(":cp {} {POD}:nginx:/tmp/up.txt\r", down.display()));
    wait_until("upload", || {
        s.api.file(FS, "/tmp/up.txt").as_deref() == Some(&b"and back again"[..])
    });
    s.term.expect("copied 1 file(s)");
}

#[test]
fn create_from_a_template_and_apply_a_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let editor = home.join("editor.sh");
        std::fs::write(
            &editor,
            "#!/bin/sh\nsed 's/my-config/made-by-k9rs/' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
        )
        .expect("script");
        std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        vec![("EDITOR".into(), editor.display().to_string())]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":configmaps\r");
    s.term.expect("DATA");
    s.term.send("\x0e");
    s.term.expect("Applied configmaps default/made-by-k9rs");
    // And as a row of the table (namespace, then name).
    wait_until("the new row", || {
        s.term
            .screen()
            .lines()
            .any(|l| l.trim_start_matches('│').starts_with("made-by-k9rs "))
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("m.yaml");
    std::fs::write(
        &file,
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: applied-one\n---\n\
         apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: applied-two\n",
    )
    .expect("manifest");
    s.term.send(&format!(":apply {}\r", file.display()));
    s.term.expect("applied-two");
    s.term.expect("applied-one");
}
