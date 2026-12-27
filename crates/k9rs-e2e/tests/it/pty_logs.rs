//! Log view flows through the real binary against the fake API.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use crate::util::{start, wait_until, write_config};
use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Options;
use serde_json::json;

const ESC: &str = "\x1b";

fn delete_pod(s: &Session, name: &str) {
    let store = s.api.store();
    let pods = store.find("", "v1", "pods").expect("pods");
    store
        .delete(&pods, Some("default"), name)
        .expect("delete pod");
}

#[test]
fn logs_of_pods_picked_by_label_name_or_previous_instance() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":logs -p /crashloop\r");
    s.term.expect("(previous)");
    s.term.expect("previous, ");
    s.term.expect("crashloop/");
    s.term.send(ESC);
    s.term.expect("db-0");
    s.term.send(":logs -p /^db-\r");
    s.term.expect("no previous logs");
    s.term.send(ESC);
    // The flash outlives the view: wait for the table itself.
    s.term.expect("┌ pods(default)");

    s.term.send(":logs /^db-\r");
    s.term.expect("db-0/postgres");
    s.term.send(ESC);
    s.term.expect("crashloop");
    s.term.send(":logs /(\r");
    s.term.expect("bad pod name regex");
    s.term.send(":logs /nothing-like-it\r");
    s.term.expect("no pods match /nothing-like-it");

    // By label: a notice when they are all gone.
    s.term.send(":logs -l app=web\r");
    s.term.expect("web-7d9f8b6c5-abcde/nginx");
    s.term.expect("web-7d9f8b6c5-fghij/nginx");
    delete_pod(&s, "web-7d9f8b6c5-abcde");
    delete_pod(&s, "web-7d9f8b6c5-fghij");
    s.term
        .expect("all pods matching app=web are gone (waiting for new ones)");
    s.term.expect("no pods match app=web");
}

#[test]
fn logs_of_a_container_and_of_workloads() {
    const LONELY: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: lonely, namespace: default}\nspec:\n  replicas: 0\n  selector: {matchLabels: {app: lonely}}\n  template:\n    metadata: {labels: {app: lonely}}\n    spec: {containers: [{name: c, image: i}]}\n";
    let opts = Options {
        extra_fixtures: vec![LONELY.to_owned()],
        ..Options::default()
    };
    let Some(mut s) = start(opts, &[], &[]) else {
        return;
    };
    // A pod of several containers offers a picker.
    s.term.send("/fghij\r");
    s.term.expect_gone("pending-pod");
    s.term.send("l");
    let screen = s.term.expect("Logs of which container?");
    for item in ["all containers", "nginx", "sidecar"] {
        assert!(screen.contains(item), "missing {item:?} in:\n{screen}");
    }
    s.term.send("jj\r"); // the third item
    s.term.expect("default/web-7d9f8b6c5-fghij:sidecar");

    // A deployment's logs include a pod created later.
    s.term.send(":deploy\r");
    s.term.expect("lonely");
    s.term.send("/web\r");
    s.term.expect("deployments(default)[1] /web");
    s.term.send("l");
    s.term.expect("logs default/web");
    s.term.expect("web-7d9f8b6c5-abcde/nginx");
    let pods = s.api.store().find("", "v1", "pods").expect("pods resource");
    s.api
        .store()
        .create(
            &pods,
            Some("default"),
            json!({
                "metadata": {"name": "web-late", "labels": {"app": "web"}},
                "spec": {"nodeName": "k9rs-worker", "containers": [{"name": "nginx", "image": "nginx"}]},
            }),
        )
        .expect("create");
    s.term.expect("web-late/nginx");

    s.term.send(":deploy /lonely\r");
    s.term.expect("deployments(default)[1] /lonely");
    s.term.send("l");
    s.term.expect("no pods match app=lonely");
}

#[test]
fn json_logs_pretty_print_filter_by_level_and_jaq_and_pipe() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":pipe\r");
    s.term.expect("pipe works in a log view");
    s.term.send(":pods demo\r");
    s.term.expect("json-logger");
    s.term.send("l");
    s.term.expect("logs demo/json-logger");
    let pretty = s.term.expect("upstream reset");
    assert!(!pretty.contains("\"msg\""), "not pretty:\n{pretty}");

    // A command on the shown lines.
    s.term.send("|");
    s.term.expect("Pipe log lines to command");
    s.term.send("grep -c upstream\r");
    s.term.expect("pipe grep -c upstream");
    s.term.send(ESC);
    s.term.expect_gone("pipe grep");
    s.term.send("|");
    s.term.expect("Pipe log lines to command");
    // Up recalls the command; replace it by one whose output is lines.
    s.term.send("\x1b[A");
    s.term.expect("grep -c upstream");
    for _ in 0.."-c upstream".len() {
        s.term.send("\x7f");
    }
    s.term.send("slow\r");
    s.term.expect("pipe grep slow");
    s.term.expect("\"msg\":\"slow request\"");
    // Not a single look at the screen: the frame may still be half drawn.
    s.term.expect_gone("request handled");
    s.term.send(ESC);
    s.term.expect_gone("pipe grep");

    s.term.send("J");
    s.term.expect("\"msg\":\"request handled\"");
    s.term.send("J");
    s.term.expect_gone("\"msg\"");

    s.term.send("E");
    s.term.expect("jaq filter for JSON lines");
    s.term
        .send("select(.level == \"error\") | \"ERR \\(.status)\"\r");
    s.term.expect("ERR 502");
    s.term.expect_gone("request handled");
    s.term.send("E");
    s.term.expect("jaq filter for JSON lines");
    s.term.send(" | nope\r");
    s.term.expect("unknown filter `nope`");
    // The working expression stays in force.
    s.term.expect("ERR 502");

    // Levels, on a fresh view: all -> warn+ -> error+.
    s.term.send(ESC);
    s.term.expect_gone("logs demo/json-logger");
    s.term.send("l");
    s.term.expect("request handled");
    s.term.send("L");
    s.term.expect_gone("request handled");
    s.term.expect("slow request");
    s.term.send("L");
    s.term.expect_gone("slow request");
    s.term.expect("upstream reset");
}

/// The contents of `path` once it holds `needle`.
fn read_when(path: &Path, needle: &str) -> String {
    let mut text = String::new();
    wait_until(&format!("{needle:?} in {}", path.display()), || {
        text = std::fs::read_to_string(path).unwrap_or_default();
        text.contains(needle)
    });
    text
}

#[test]
fn muted_sources_interactive_pipes_saved_lines_and_log_settings() {
    let out = tempfile::tempdir().expect("tempdir");
    let file = out.path().join("piped");
    let dumps = out.path().join("dumps");
    let config = format!(
        "k9s:\n  screenDumpDir: {}\nk9rs:\n  logs:\n    json_pretty: false\n",
        dumps.display()
    );
    let mut home = PathBuf::new();
    let Some(mut s) = Session::start_with(Options::default(), &[], |h| {
        h.clone_into(&mut home);
        write_config(h, "config.yaml", &config);
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    // Saved logs go to the configured dump dir.
    s.term.send("l");
    s.term.expect("logs default/");
    s.term.send("s");
    s.term.expect("saved ");
    let context = dumps.join("k9rs-fake/k9rs-fake");
    assert_eq!(std::fs::read_dir(&context).expect("dump dir").count(), 1);
    s.term.send(ESC);
    s.term.expect_gone("logs default/");

    s.term.send(":logs /fghij\r");
    s.term.expect("web-7d9f8b6c5-fghij/sidecar");
    s.term.expect("web-7d9f8b6c5-fghij/nginx");
    // `:logs` views save to the dump dir too (they once used the default).
    s.term.send("s");
    wait_until("a second dump file", || {
        std::fs::read_dir(&context).is_ok_and(|d| d.count() == 2)
    });
    s.term.send("P");
    s.term.expect("space mute/unmute");
    s.term.send(" ");
    s.term.expect("muted:1");
    s.term.send(ESC);
    s.term.expect_gone("space mute/unmute");

    // Command, then tick "sh -c" and "interactive".
    let entries = s.term.alt_screen_entries();
    s.term.send("|");
    s.term.expect("Pipe log lines to command");
    s.term.send(&format!("cat > '{}'", file.display()));
    s.term.send("\t \t \r");
    let text = read_when(&file, "fghij");
    // The muted source (the first one) is not part of what is shown.
    assert!(text.contains("nginx") != text.contains("sidecar"), "{text}");
    let state = read_when(&home.join("state/k9rs/state.yaml"), "pipe_history");
    assert!(state.contains("cat > "), "{state}");
    // Keys typed before k9rs takes the terminal back are discarded with it.
    wait_until("the TUI to be back", || {
        s.term.alt_screen_entries() > entries
    });

    // `json_pretty: false` shows JSON lines as they are.
    s.term.send(":logs /json-logger demo\r");
    s.term.expect("\"msg\":\"upstream reset\"");
}
