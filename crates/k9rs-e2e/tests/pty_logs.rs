//! Log view flows through the real binary against the fake API.
#![cfg(unix)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::Options;

fn delete_pod(s: &Session, name: &str) {
    let store = s.api.store();
    let pods = store.find("", "v1", "pods").expect("pods");
    store
        .delete(&pods, Some("default"), name)
        .expect("delete pod");
}

#[test]
fn logs_of_pods_picked_by_label_and_a_notice_when_they_are_all_gone() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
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
fn logs_of_pods_picked_by_a_name_regex() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":logs /^db-\r");
    s.term.expect("db-0/postgres");
    s.term.send("\x1b");
    s.term.expect("crashloop");
    s.term.send(":logs /(\r");
    s.term.expect("bad pod name regex");
    s.term.send(":logs /nothing-like-it\r");
    s.term.expect("no pods match /nothing-like-it");
}

/// The contents of `path` once it holds `needle`.
fn read_when(path: &PathBuf, needle: &str) -> String {
    let end = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < end,
            "{} never held {needle:?}: {text}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_source_list_mutes_and_an_interactive_pipe_gets_the_lines_and_is_remembered() {
    let out = tempfile::tempdir().expect("tempdir");
    let file = out.path().join("piped");
    let mut home = PathBuf::new();
    let Some(mut s) = Session::start_with(Options::default(), &[], |h| {
        h.clone_into(&mut home);
        Vec::new()
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":logs /fghij\r");
    s.term.expect("web-7d9f8b6c5-fghij/sidecar");
    s.term.send("P");
    s.term.expect("space mute/unmute");
    s.term.send(" ");
    s.term.expect("muted:1");
    s.term.send("\x1b");
    s.term.expect_gone("space mute/unmute");

    // Command, then tick "sh -c" and "interactive".
    let command = format!("cat > '{}'", file.display());
    s.term.send("|");
    s.term.expect("Pipe log lines to command");
    s.term.send(&command);
    s.term.send("\t \t \r");
    let text = read_when(&file, "web-7d9f8b6c5-fghij");
    // The muted source (the first one) is not part of what is shown.
    assert!(
        !text.contains("fghij/nginx") || !text.contains("fghij/sidecar"),
        "{text}"
    );
    let state = read_when(&home.join("state/k9rs/state.yaml"), "pipe_history");
    assert!(state.contains("cat > "), "{state}");
}

#[test]
fn a_jaq_expression_filters_json_lines_and_a_bad_one_is_reported() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":logs /json-logger demo\r");
    s.term.expect("request handled");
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
}

#[test]
fn logs_dash_p_reads_the_previous_instance_of_restarted_containers() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":logs -p /crashloop\r");
    s.term.expect("(previous)");
    s.term.expect("previous, ");
    s.term.expect("crashloop/");
    s.term.send("\x1b");
    s.term.expect("db-0");
    s.term.send(":logs -p /^db-\r");
    s.term.expect("no previous logs");
}
