//! PTY tests of how views look: UI settings, skins, columns, context pins,
//! warning markers and the events tab.
#![cfg(unix)]

use crate::util::{start, wait_until, write_config};
use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::{CONTEXT, CONTEXT_KUBE_SYSTEM, Options};
use serde_json::{Value, json};

const ESC: &str = "\x1b";

/// Position of the first line containing `needle`.
fn line_of(screen: &str, needle: &str) -> usize {
    screen
        .lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no {needle:?} in\n{screen}"))
}

#[test]
fn ui_settings_the_last_view_and_a_view_sort_shape_the_screen() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        write_config(
            home,
            "config.yaml",
            "k9s:\n  noExitOnCtrlC: true\n  liveViewAutoRefresh: true\n  ui:\n    crumbsless: true\n    logo: MYLOGO\n    \
             useFullGVRTitle: true\n    defaultsToFullScreen: true\n    eventMarkers: true\n",
        );
        write_config(
            home,
            "views.yaml",
            "views:\n  v1/namespaces:\n    sortColumn: NAME:desc\n",
        );
        let state = home.join("state/k9rs");
        std::fs::create_dir_all(&state).expect("mkdir");
        std::fs::write(
            state.join("state.yaml"),
            format!("contexts:\n  k9rs-fake/{CONTEXT}:\n    view: deploy\n"),
        )
        .expect("state");
        Vec::new()
    }) else {
        return;
    };
    // The last view of the context opens again.
    s.term.expect("apps/v1/deployments(default)");
    s.term.send(":pods\r");
    let screen = s.term.expect("v1/pods(default)");
    assert!(screen.contains("MYLOGO"), "{screen}");
    assert!(
        !screen.contains(" pods(default) "),
        "crumbs shown:\n{screen}"
    );
    // Warning markers are on from the start.
    s.term.expect(" EV ");
    s.term.expect("⚠");
    s.term.send("y");
    s.term.expect("apiVersion");
    s.term.expect_gone("MYLOGO");
    s.term.send(ESC);
    s.term.expect("MYLOGO");
    s.term.send(":ns\r");
    s.term.expect_gone("crashloop");
    let screen = s.term.expect("kube-system");
    assert!(
        line_of(&screen, "│kube-system") < line_of(&screen, "│demo"),
        "{screen}"
    );
    // A live view follows the object.
    s.term.send("/demo\r");
    s.term.expect("v1/namespaces[1] /demo");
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
    s.term.send(ESC);
    s.term.expect_gone("yes-indeed");
    // ctrl-c is switched off.
    s.term.send("\x03");
    s.term.send(":deploy\r");
    s.term.expect("deployments(default)");
    s.term.send(":q\r");
    assert_eq!(s.term.wait_exit(WAIT), Some(0));
}

/// Wait for an empty cell in the middle of the table to have a background that
/// `want` accepts: a frame can be half drawn when a wait for its text returns.
fn wait_painted(s: &Session, want: impl Fn(Option<vt100::Color>) -> bool) {
    wait_until("the skin's background", || want(s.term.background(30, 100)));
}

#[test]
fn each_context_has_its_skin_and_pins_switch_on_alt_digits() {
    let files = &[
        (
            "config.yaml",
            "k9rs:\n  skins:\n  - {match: '^k9rs-fake$', skin: navy}\n",
        ),
        ("skins/navy.yaml", "k9s:\n  body:\n    bgColor: navy\n"),
        (
            "skins/blue.yaml",
            "k9s:\n  body:\n    bgColor: '#0000ff'\n  views:\n    table:\n      bgColor: '#0000ff'\n",
        ),
        (
            "clusters/k9rs-fake/k9rs-fake-system/config.yaml",
            "k9s:\n  skin: blue\n",
        ),
    ];
    let Some(mut s) = start(Options::default(), files, &[]) else {
        return;
    };
    s.term.expect("pods(default)[");
    // Palette entry 4 is `navy`.
    let navy = Some(vt100::Color::Idx(4));
    wait_painted(&s, |cell| cell == navy);

    s.term.send(":pin\r");
    s.term.expect("to alt-1");
    s.term.send(&format!(":pin {CONTEXT_KUBE_SYSTEM}\r"));
    s.term.expect("pinned k9rs-fake-system to alt-2");
    s.term.send(":ctx\r");
    let screen = s.term.expect("PIN");
    assert!(screen.contains(CONTEXT_KUBE_SYSTEM), "{screen}");
    s.term.expect("alt-2");
    s.term.send("\x1b2");
    s.term.expect_gone("contexts");
    s.term.expect("Context: k9rs-fake-system");
    s.term.expect("coredns");
    wait_painted(&s, |cell| cell != navy);
    s.term.send("\x1b1");
    s.term.expect("crashloop");
    wait_painted(&s, |cell| cell == navy);
    s.term.send("\x1b3");
    s.term.expect("no context pinned to alt-3");
}

#[test]
fn the_column_picker_hides_a_column_for_the_kind() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.expect("READY");
    s.term.send("C");
    s.term.expect("[x] NAME");
    // NAME is first; move down to READY and hide it.
    s.term.send("jj ");
    s.term.expect("[ ] READY");
    s.term.send("\r");
    s.term.expect_gone("Columns");
    s.term.expect_gone("READY");
    // A new table of the same kind, in another view, keeps the choice.
    s.term.send(":svc\r");
    s.term.expect("services(");
    s.term.send(":pods\r");
    s.term.expect("STATUS");
    s.term.expect_gone("READY");
    // `r` goes back to the default columns.
    s.term.send("C");
    s.term.expect("[ ] READY");
    s.term.send("r");
    s.term.expect("READY");
}

fn event(name: &str, uid: &Value, message: &str) -> Value {
    json!({
        "metadata": {"name": name},
        "involvedObject": {"kind": "Pod", "name": "crashloop", "namespace": "default", "uid": uid},
        "type": "Warning", "reason": "BackOff", "message": message, "count": 3,
        "lastTimestamp": "2026-01-02T03:04:05Z",
    })
}

#[test]
fn warned_rows_are_marked_and_shift_e_follows_one_objects_events() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let marked = |screen: &str| {
        let mark = |name: &str| screen.lines().any(|l| l.contains(name) && l.contains('⚠'));
        mark("crashloop") && !mark("db-0")
    };
    // In a table of one kind, then in a mixed one.
    // `db-0` is on screen before the new table is, and a key pressed then is
    // about the old one: wait for the new view itself.
    for (view, shown) in [
        (":pods\r", "pods(default)   pods(default)"),
        (":pods,deploy\r", "pods,deploy(default)[7]"),
    ] {
        s.term.send(view);
        s.term.expect(shown);
        s.term.expect("db-0");
        s.term.expect_gone(" EV ");
        s.term.send("W");
        s.term.expect(" EV ");
        s.term
            .wait_until(WAIT, marked)
            .expect("only the warned pod is marked");
        s.term.send("W");
        s.term.expect_gone(" EV ");
    }

    let store = s.api.store();
    let events = store.find("", "v1", "events").expect("events");
    let uid = store
        .list("", "pods", Some("default"))
        .1
        .iter()
        .find_map(|p| (p["metadata"]["name"] == "crashloop").then(|| p["metadata"]["uid"].clone()));
    let uid = uid.expect("crashloop fixture");
    let create = |e: Value| {
        store
            .create(&events, Some("default"), e)
            .expect("create event");
    };
    create(event("mine", &uid, "first-own-event"));
    create(event("other", &json!("someone-else"), "foreign-event"));
    s.term.send(":pods /crashloop\r");
    s.term.expect("pods(default)[1] /crashloop");
    s.term.send("E");
    s.term.expect("events(crashloop)");
    s.term.expect("first-own-event");
    assert!(!s.term.screen().contains("foreign-event"));
    let mut later = event("newer", &uid, "second-own-event");
    later["lastTimestamp"] = json!("2026-06-02T03:04:05Z");
    create(later);
    let screen = s.term.expect("second-own-event");
    assert!(
        line_of(&screen, "second-own-event") < line_of(&screen, "first-own-event"),
        "{screen}"
    );
    s.term.send(ESC);
    s.term.expect_gone("events(crashloop)");
}
