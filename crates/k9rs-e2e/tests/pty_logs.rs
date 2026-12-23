//! Log view flows through the real binary against the fake API.
#![cfg(unix)]

use k9rs_e2e::pty::Session;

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
