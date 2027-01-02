//! Tests of the UI root.

use super::export::write_dump;
use super::*;
use crate::msg::ViewId;
use k9rs_core::{CellValue, ColumnSpec, Delta, Gvr, Health, Key, KeyCode, ObjectKey, Row};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

#[test]
fn saved_tables_show_control_and_hidden_characters() {
    let dir = tempfile::tempdir().expect("tempdir");
    let csv = "NAME,NOTE\nweb,\"a\u{1b}[2J\u{202e}b\u{200b}\r\nc\td\"\n";
    let path = write_dump(dir.path(), "pods", Some("ns"), csv).expect("saved");
    assert_eq!(
        std::fs::read_to_string(path).expect("read"),
        "NAME,NOTE\nweb,\"a<U+001B>[2J<U+202E>b<U+200B><U+000D>\nc\td\"\n"
    );
}

fn key(c: char) -> Action {
    Action::Key(Key::new(KeyCode::Char(c)))
}

fn root_with_table() -> (Root, UnboundedReceiver<CtlMsg>) {
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
    let gvr = Gvr::new("k9rs.view", "1", "pods");
    ui_tx.send(UiCmd::ResetAll).unwrap();
    ui_tx
        .send(UiCmd::PushTable {
            gvr: gvr.clone(),
            title: "pods".into(),
        })
        .unwrap();
    root.handle_action(&Action::Render);
    root.handle_action(&Action::SetColumns(
        gvr.clone(),
        vec![ColumnSpec::text("NAME")],
    ));
    let row = Row {
        key: ObjectKey::new(gvr.clone(), Some("ns".into()), "web"),
        cells: vec![CellValue::Text("web".into())],
        health: Health::Ok,
        labels: k9rs_core::Labels::default(),
    };
    root.handle_action(&Action::TableDelta(gvr, Delta::reset([row])));
    (root, ctl_rx)
}

#[test]
fn row_keys_become_select_messages() {
    let (mut root, mut rx) = root_with_table();
    assert_eq!(root.depth(), 1);
    root.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
    for c in ['y', 'd', 'l', 'p', 'x'] {
        root.handle_action(&key(c));
    }
    let want = [
        Intent::Drill,
        Intent::Yaml,
        Intent::Describe,
        Intent::Logs,
        Intent::PreviousLogs,
        Intent::Decode,
    ]
    .map(|intent| CtlMsg::Select {
        key: "ns/web".into(),
        intent,
    });
    assert_eq!(ctl_msgs(&mut rx), want);
}

#[test]
fn shift_y_and_shift_t_ask_why_and_for_the_timeline() {
    let (mut root, mut rx) = root_with_table();
    root.handle_action(&key('Y'));
    root.handle_action(&key('T'));
    let want = [Intent::Why, Intent::Timeline].map(|intent| CtlMsg::Select {
        key: "ns/web".into(),
        intent,
    });
    assert_eq!(ctl_msgs(&mut rx), want);
}

#[test]
fn enter_on_a_why_line_opens_its_object_and_r_reads_again() {
    use k9rs_resources::why::{Finding, Level};
    let (ctl_tx, mut rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
    let pod = ObjectKey::new(Gvr::pods(), Some("ns".into()), "web-1");
    let mut view = k9rs_tui::FindingsView::loading("why(web)", "…");
    view.set(vec![
        Finding::new(0, Level::Critical, "web-1  0/1  Error").to(pod.clone()),
    ]);
    let (again, mut asked) = unbounded_channel();
    ui_tx
        .send(UiCmd::PushWhy(crate::why_view::SharedWhy::new(view, again)))
        .unwrap();
    root.handle_action(&Action::Render);
    root.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
    assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Open(pod)]);
    root.handle_action(&key('r'));
    assert_eq!(asked.try_recv(), Ok(()));
}

/// A table (view 1) with a detail view (view 2) on it.
fn root_with_detail() -> (Root, UnboundedSender<UiCmd>, UnboundedReceiver<CtlMsg>) {
    let (ctl_tx, ctl_rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
    ui_tx.send(tag(1, None, None)).unwrap();
    ui_tx
        .send(UiCmd::PushTable {
            gvr: Gvr::new("k9rs.view", "1", "pods"),
            title: "pods".into(),
        })
        .unwrap();
    ui_tx.send(tag(2, Some(1), None)).unwrap();
    ui_tx.send(detail("yaml web")).unwrap();
    root.handle_action(&Action::Render);
    (root, ui_tx, ctl_rx)
}

fn tag(id: ViewId, under: Option<ViewId>, replaces: Option<ViewId>) -> UiCmd {
    UiCmd::Tag {
        id,
        under,
        replaces,
    }
}

fn detail(title: &str) -> UiCmd {
    UiCmd::PushDetail {
        title: title.into(),
        text: "a: 1".into(),
    }
}

/// Esc closes the detail view before what the controller sent for it arrives.
fn closed_detail() -> (Root, UnboundedSender<UiCmd>, UnboundedReceiver<CtlMsg>) {
    let (mut root, ui_tx, mut rx) = root_with_detail();
    root.handle_action(&Action::Key(Key::new(KeyCode::Esc)));
    assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(vec![2])]);
    (root, ui_tx, rx)
}

#[test]
fn a_push_onto_a_closed_view_is_refused() {
    let (mut root, ui_tx, mut rx) = closed_detail();
    ui_tx.send(tag(3, Some(2), None)).unwrap();
    ui_tx.send(detail("describe web")).unwrap();
    root.handle_action(&Action::Render);
    assert_eq!(root.depth(), 1);
    assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(vec![3])]);
}

#[test]
fn new_text_for_a_closed_view_leaves_the_one_below_alone() {
    let (mut root, ui_tx, _rx) = closed_detail();
    ui_tx
        .send(UiCmd::SetDetailText {
            view: Some(2),
            text: "a: 2".into(),
        })
        .unwrap();
    root.handle_action(&Action::Render);
    assert_eq!(root.depth(), 1);
    assert_eq!(root.title(), "pods");
}

#[test]
fn a_replacement_of_a_closed_view_is_refused() {
    // What a permission change does to the view it reopens.
    let (mut root, ui_tx, mut rx) = closed_detail();
    ui_tx.send(tag(3, Some(1), Some(2))).unwrap();
    ui_tx.send(detail("yaml web")).unwrap();
    root.handle_action(&Action::Render);
    assert_eq!(root.depth(), 1);
    assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(vec![3])]);
    // And one still there is swapped.
    let (mut root, ui_tx, mut rx) = root_with_detail();
    ui_tx.send(tag(3, Some(1), Some(2))).unwrap();
    ui_tx.send(detail("yaml web-2")).unwrap();
    root.handle_action(&Action::Render);
    assert_eq!((root.depth(), root.title().as_str()), (2, "yaml web-2"));
    let sent = ctl_msgs(&mut rx);
    assert!(sent.is_empty(), "{sent:?}");
}

#[test]
fn minus_collapses_in_xray_and_goes_back_elsewhere() {
    use k9rs_resources::tree::TreeNode;
    use k9rs_tui::TreeView;
    let node = |name: &str, children| TreeNode {
        key: ObjectKey::new(Gvr::pods(), Some("ns".into()), name),
        kind: "Pod".into(),
        name: name.into(),
        status: Health::Ok,
        children,
        edge: None,
    };
    let (mut root, mut rx) = root_with_table();
    root.handle_action(&key('-'));
    assert_eq!(ctl_msgs(&mut rx), [CtlMsg::LastView]);
    let tree = crate::xray::SharedTree::new(TreeView::new(vec![node(
        "parent",
        vec![node("child", Vec::new())],
    )]));
    let (ui_tx, ui_rx) = unbounded_channel();
    root.ui_rx = ui_rx;
    ui_tx.send(UiCmd::PushTree(tree)).unwrap();
    root.handle_action(&Action::Render);
    let screen =
        |root: &mut Root| k9rs_testkit::render_to_string(80, 20, |f| root.draw(f, f.area()));
    assert!(screen(&mut root).contains("child"));
    root.handle_action(&key('-'));
    assert!(!screen(&mut root).contains("child"), "collapsed");
    let sent = ctl_msgs(&mut rx);
    assert!(sent.is_empty(), "{sent:?}");
}

#[test]
fn keys_say_which_view_they_were_pressed_in() {
    let (mut root, _ui, mut rx) = root_with_detail();
    root.handle_action(&key('m'));
    assert_eq!(
        ctl_msgs(&mut rx),
        [CtlMsg::On {
            view: 2,
            msg: Box::new(CtlMsg::ToggleManaged),
        }]
    );
}

#[test]
fn q_quits_at_root_and_prompt_commands_reach_controller() {
    let (mut root, mut rx) = root_with_table();
    assert_eq!(root.handle_action(&key('q')), vec![Action::Quit]);
    root.handle_action(&key(':'));
    for c in "ctx".chars() {
        root.handle_action(&key(c));
    }
    let out = root.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
    assert!(!out.iter().any(|a| matches!(a, Action::Command(_))));
    assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Command("ctx".into())]);
}

// ---- new keys, clipboard, terminal title, highlighting ----

use crate::clipboard::{Clipboard, Method};
use crate::terminal_title::TerminalTitle;
use crate::testutil::Sink;
use std::sync::{Arc, Mutex};

/// Records what was copied.
#[derive(Clone, Default)]
struct Copies(Arc<Mutex<Vec<String>>>);
impl Clipboard for Copies {
    fn copy(&mut self, text: &str) -> Result<Method, String> {
        self.0.lock().unwrap().push(text.to_owned());
        Ok(Method::System)
    }
}

fn ctl_msgs(rx: &mut UnboundedReceiver<CtlMsg>) -> Vec<CtlMsg> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|m| !matches!(m, CtlMsg::Snapshot { .. }))
        .collect()
}

#[test]
fn c_copies_the_row_name_and_never_asks_the_controller() {
    let (root, mut rx) = root_with_table();
    let copies = Copies::default();
    let mut root = root.with_clipboard(Box::new(copies.clone()));
    let out = root.handle_action(&key('c'));
    assert_eq!(*copies.0.lock().unwrap(), ["web"]);
    assert!(
        out.iter()
            .any(|a| matches!(a, Action::Status(s) if s.contains("copied")))
    );
    let sent = ctl_msgs(&mut rx);
    assert!(sent.is_empty(), "{sent:?}");
}

#[test]
fn c_on_nodes_goes_to_the_controller_unless_read_only() {
    // Cordon when writable; copies like any other table in read-only mode.
    for read_only in [false, true] {
        let (ctl_tx, mut rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let copies = Copies::default();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false)
            .with_read_only(read_only)
            .with_clipboard(Box::new(copies.clone()));
        let gvr = Gvr::new("k9rs.view", "1", "nodes");
        ui_tx
            .send(UiCmd::PushTable {
                gvr: gvr.clone(),
                title: "nodes".into(),
            })
            .unwrap();
        root.handle_action(&Action::Render);
        root.handle_action(&Action::SetColumns(
            gvr.clone(),
            vec![ColumnSpec::text("NAME")],
        ));
        let row = Row {
            key: ObjectKey::new(gvr.clone(), None, "n1"),
            cells: vec![CellValue::Text("n1".into())],
            health: Health::Ok,
            labels: k9rs_core::Labels::default(),
        };
        root.handle_action(&Action::TableDelta(gvr, Delta::reset([row])));
        root.handle_action(&key('c'));
        let msgs = ctl_msgs(&mut rx);
        let text = copies.0.lock().unwrap().clone();
        if read_only {
            assert_eq!(text, ["n1"]);
            assert!(msgs.is_empty(), "{msgs:?}");
        } else {
            assert!(text.is_empty(), "{text:?}");
            assert!(matches!(msgs.as_slice(), [CtlMsg::Key { .. }]), "{msgs:?}");
        }
    }
}

#[test]
fn copied_cluster_text_cannot_carry_controls_or_bidi() {
    let (root, _rx) = root_with_table();
    let copies = Copies::default();
    let mut root = root.with_clipboard(Box::new(copies.clone()));
    root.copy("view", "a: 1\r\nb: \u{9b}2J\u{202e}\rc");
    assert_eq!(
        *copies.0.lock().unwrap(),
        ["a: 1\nb: <U+009B>2J<U+202E><U+000D>c"]
    );
}

#[test]
fn c_in_a_detail_view_copies_its_text() {
    let (ctl_tx, mut rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let copies = Copies::default();
    let mut root =
        Root::new(ctl_tx, ui_rx, Theme::default(), false).with_clipboard(Box::new(copies.clone()));
    ui_tx
        .send(UiCmd::PushDetail {
            title: "yaml ns/web".into(),
            text: "kind: Pod\nmetadata:\n  name: web\n".into(),
        })
        .unwrap();
    root.handle_action(&Action::Render);
    root.handle_action(&key('c'));
    assert_eq!(
        *copies.0.lock().unwrap(),
        ["kind: Pod\nmetadata:\n  name: web\n"]
    );
    // `x` / `m` are the controller's business.
    root.handle_action(&key('x'));
    root.handle_action(&key('m'));
    assert_eq!(
        ctl_msgs(&mut rx),
        [CtlMsg::ToggleDecode, CtlMsg::ToggleManaged]
    );
    // Replacing the text keeps the title and updates what `c` copies.
    ui_tx
        .send(UiCmd::SetDetailText {
            view: None,
            text: "a: 1\n".into(),
        })
        .unwrap();
    root.handle_action(&Action::Render);
    assert_eq!(root.title(), "yaml ns/web");
    root.handle_action(&key('c'));
    assert_eq!(copies.0.lock().unwrap().last().unwrap(), "a: 1\n");
    assert_eq!(root.depth(), 1);
}

#[test]
fn digits_in_a_log_view_choose_the_time_window() {
    use crate::logs::{SharedLog, Window};
    use k9rs_tui::{LogView, LogViewConfig};
    let (ctl_tx, mut rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
    let log = SharedLog::new(LogView::new(LogViewConfig::default()));
    ui_tx
        .send(UiCmd::PushTable {
            gvr: Gvr::new("k9rs.view", "1", "pods"),
            title: "pods".into(),
        })
        .unwrap();
    ui_tx.send(UiCmd::PushLog(log)).unwrap();
    root.handle_action(&Action::Render);
    assert_eq!(root.depth(), 2);
    for c in ['0', '3', '6', '9'] {
        root.handle_action(&key(c));
    }
    assert_eq!(
        ctl_msgs(&mut rx),
        [
            CtlMsg::LogWindow(Window::Tail),
            CtlMsg::LogWindow(Window::Last(300)),
            CtlMsg::LogWindow(Window::Last(3600)),
        ]
    );
    // Esc drops the view (and with it the stream).
    root.handle_action(&Action::Key(Key::new(KeyCode::Esc)));
    assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(Vec::new())]);
}

#[test]
fn terminal_title_follows_the_header_and_is_restored() {
    use k9rs_tui::chrome::HeaderInfo;
    let sink = Sink::default();
    let (ctl_tx, _rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false)
        .with_terminal_title(TerminalTitle::new(Box::new(sink.clone())));
    let header = |ns: &str| HeaderInfo {
        context: "prod".into(),
        namespace: ns.into(),
        ..HeaderInfo::default()
    };
    ui_tx.send(UiCmd::Header(header("kube-system"))).unwrap();
    ui_tx.send(UiCmd::Header(header("kube-system"))).unwrap();
    ui_tx.send(UiCmd::Header(header("all"))).unwrap();
    root.handle_action(&Action::Render);
    assert_eq!(
        sink.text(),
        "\x1b[22;0t\x1b]0;k9rs: prod/kube-system\x07\x1b]0;k9rs: prod/all\x07"
    );
    drop(root);
    assert!(sink.text().ends_with("\x1b[23;0t"));
}

#[test]
fn a_double_click_opens_the_row() {
    let (ctl_tx, mut rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), true);
    let gvr = Gvr::new("k9rs.view", "1", "pods");
    ui_tx.send(UiCmd::ResetAll).unwrap();
    ui_tx
        .send(UiCmd::PushTable {
            gvr: gvr.clone(),
            title: "pods".into(),
        })
        .unwrap();
    root.handle_action(&Action::Render);
    root.handle_action(&Action::SetColumns(
        gvr.clone(),
        vec![ColumnSpec::text("NAME")],
    ));
    let row = Row {
        key: ObjectKey::new(gvr.clone(), Some("ns".into()), "web"),
        cells: vec![CellValue::Text("web".into())],
        health: Health::Ok,
        labels: k9rs_core::Labels::default(),
    };
    root.handle_action(&Action::TableDelta(gvr, Delta::reset(vec![row])));
    let text = k9rs_testkit::render_to_string(80, 20, |f| root.draw(f, f.area()));
    let line = text.lines().position(|l| l.contains("web")).expect("row");
    let click = Action::Mouse(MouseAction::Click {
        col: 4,
        row: u16::try_from(line).unwrap(),
    });
    root.handle_action(&click);
    assert!(ctl_msgs(&mut rx).is_empty(), "one click only selects");
    root.handle_action(&click);
    assert!(ctl_msgs(&mut rx).iter().any(|m| matches!(
        m,
        CtlMsg::Select {
            intent: Intent::Drill,
            ..
        }
    )));
}

#[test]
fn tab_keys_change_the_layout_and_tell_the_controller() {
    let (mut root, mut rx) = root_with_table();
    let alt = |c| {
        Action::Key(Key {
            alt: true,
            ..Key::new(KeyCode::Char(c))
        })
    };
    // One tab: `f1` is left to the view.
    root.handle_action(&Action::Key(Key::new(KeyCode::F(1))));
    assert!(matches!(ctl_msgs(&mut rx).as_slice(), [CtlMsg::Key { .. }]));
    root.handle_action(&alt('t'));
    let got = ctl_msgs(&mut rx);
    let [CtlMsg::Layout { layout, open }] = got.as_slice() else {
        panic!("{got:?}");
    };
    assert_eq!(open, &Some((layout.focused(), None)));
    let old_table =
        Action::TableDelta(Gvr::new("k9rs.view", "1", "pods"), Delta::reset(Vec::new()));
    assert!(!root.redraws(&old_table), "in the background");
    assert!(root.redraws(&Action::Render));
    // `q` at the bottom of a pane closes it, and only then quits.
    assert_ne!(root.handle_action(&key('q')), vec![Action::Quit]);
    assert!(root.redraws(&old_table));
    assert_eq!(root.handle_action(&key('q')), vec![Action::Quit]);
    // Closing the only tab quits too.
    let close = alt('w');
    assert_eq!(root.handle_action(&close), vec![Action::Quit]);
}
