use super::*;
use crate::component::Component;
use crate::input::MouseInput;
use k9rs_core::{Action, ObjectKey, Row};
use k9rs_core::{Align, CellValue, ColumnKind, Delta, Health, Key, KeyCode};
use k9rs_testkit::render_to_string;

fn gvr() -> Gvr {
    Gvr::core("v1", "pods")
}

fn cols() -> Vec<ColumnSpec> {
    vec![
        ColumnSpec::text("NAMESPACE"),
        ColumnSpec::text("NAME"),
        ColumnSpec::text("STATUS"),
        ColumnSpec {
            name: "RESTARTS".into(),
            wide: false,
            align: Align::Right,
            kind: ColumnKind::Int,
        },
        ColumnSpec {
            name: "NODE".into(),
            wide: true,
            align: Align::Left,
            kind: ColumnKind::Text,
        },
    ]
}

fn row(name: &str, status: &str, restarts: i64, health: Health) -> Row {
    Row {
        key: ObjectKey::new(gvr(), Some("default".into()), name),
        cells: vec![
            CellValue::Text("default".into()),
            CellValue::Text(name.into()),
            CellValue::Text(status.into()),
            CellValue::Int(restarts),
            CellValue::Text("node-1".into()),
        ],
        health,
        labels: k9rs_core::Labels::default(),
    }
}

fn view() -> TableView {
    let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
        .with_now("2026-01-01T00:00:00Z".parse().unwrap())
        .with_mouse(true);
    v.handle_action(&Action::SetColumns(gvr(), cols()));
    v.handle_action(&Action::TableDelta(
        gvr(),
        Delta::reset(vec![
            row("web-2", "Running", 0, Health::Ok),
            row("api-1", "CrashLoopBackOff", 12, Health::Error),
            row("db-0", "Pending", 1, Health::Warn),
            row("job-x", "Completed", 0, Health::Completed),
        ]),
    ));
    v
}

fn press(v: &mut TableView, c: char) -> Vec<Action> {
    v.handle_action(&Action::Key(Key::new(KeyCode::Char(c))))
}

fn snapshot(v: &mut TableView, w: u16, h: u16) -> String {
    render_to_string(w, h, |f| v.draw(f, f.area()))
}

#[test]
fn an_initial_sort_applies_when_the_columns_arrive() {
    let gvr = Gvr::pods();
    let mut v = TableView::new(gvr.clone(), Arc::new(Keymap::k9s())).with_sort("AGE", true);
    let cols = ["NAME", "AGE"].map(k9rs_core::ColumnSpec::text).to_vec();
    v.handle_action(&Action::SetColumns(gvr, cols));
    assert_eq!(v.sort(), Some((1, SortDir::Desc)));
}

#[test]
fn default_sort_by_name_with_indicator() {
    let mut v = view();
    assert_eq!(v.visible_names(), ["api-1", "db-0", "job-x", "web-2"]);
    k9rs_testkit::insta::assert_snapshot!(snapshot(&mut v, 60, 6));
}

#[test]
fn shift_keys_sort_and_toggle_direction() {
    let mut v = view();
    // Shift-S sorts by STATUS ascending (case-insensitive).
    press(&mut v, 'S');
    assert_eq!(v.visible_names(), ["job-x", "api-1", "db-0", "web-2"]);
    press(&mut v, 'S');
    assert_eq!(v.visible_names(), ["web-2", "db-0", "api-1", "job-x"]);
    press(&mut v, 'N');
    assert_eq!(v.sort(), Some((1, SortDir::Asc)));
    // No AGE column in this table.
    let out = press(&mut v, 'A');
    assert!(matches!(out.as_slice(), [Action::Status(_)]));
}

#[test]
fn wide_toggle() {
    let mut v = view();
    assert!(!snapshot(&mut v, 70, 6).contains("NODE"));
    press(&mut v, 'w');
    assert!(v.is_wide());
    assert!(snapshot(&mut v, 70, 6).contains("RESTARTS  NODE"));
}

#[test]
fn filter_applies_and_highlights() {
    let mut v = view();
    v.handle_action(&Action::SetFilter("crash".into()));
    assert_eq!(v.visible_names(), ["api-1"]);
    assert_eq!(v.title(), "pods /crash");
    v.handle_action(&Action::SetFilter("!crash".into()));
    assert_eq!(v.visible_len(), 3);

    // (filter, highlighted (column, text) of the first row). The filter sees
    // the cells joined by spaces, so one match can cover several of them.
    for (filter, expected) in [
        ("r(un|ash)", &[(2, "rash")][..]),
        ("t web", &[(0, "t"), (1, "web")]),
        ("~ap1", &[(1, "ap"), (1, "1")]),
    ] {
        let mut v = view();
        v.handle_action(&Action::SetFilter(filter.into()));
        snapshot(&mut v, 60, 6);
        let row = v.index.row(0).expect(filter);
        let got: Vec<(usize, String)> = v.window_highlights_for_test()[&0]
            .iter()
            .map(|h| {
                let cell = row.cells[h.column].display(v.now);
                (h.column, cell[h.range.clone()].to_owned())
            })
            .collect();
        let expected: Vec<_> = expected
            .iter()
            .map(|(c, t)| (*c, (*t).to_owned()))
            .collect();
        assert_eq!(got, expected, "{filter}");
    }

    // The highlight reaches the screen in the theme's match colour.
    v.handle_action(&Action::SetFilter("crash".into()));
    let cell = |v: &mut TableView| {
        let buf = buffer(v, 60, 4);
        let x = (0..60).find(|&x| buf[(x, 1)].symbol() == "C").unwrap();
        buf[(x, 1)].bg
    };
    assert_eq!(cell(&mut v), Color::Yellow);
}

#[test]
fn cursor_navigation_and_clamp() {
    let mut v = view();
    press(&mut v, 'j');
    press(&mut v, 'j');
    assert_eq!(v.cursor(), 2);
    press(&mut v, 'G');
    assert_eq!(v.cursor(), 3);
    press(&mut v, 'g');
    assert_eq!(v.cursor(), 0);
    press(&mut v, 'k');
    assert_eq!(v.cursor(), 0);
    v.handle_action(&Action::Key(Key::ctrl('d')));
    assert!(v.cursor() >= 1);
}

#[test]
fn cursor_follows_the_object_and_clamps_when_rows_disappear() {
    let mut v = view();
    press(&mut v, 'G'); // web-2, the last row
    let selected = |v: &TableView| v.selected().map(|r| r.key.name.clone());
    let key = |name: &str| ObjectKey::new(gvr(), Some("default".into()), name);
    let delete = |v: &mut TableView, names: &[&str]| {
        let keys = names.iter().map(|n| key(n)).collect();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(keys)));
    };
    delete(&mut v, &["api-1"]);
    assert_eq!(selected(&v).as_deref(), Some("web-2"), "follows the object");
    press(&mut v, 'k'); // job-x
    delete(&mut v, &["job-x"]);
    assert_eq!(v.cursor(), 1, "a deleted selection keeps the index");
    assert_eq!(selected(&v).as_deref(), Some("web-2"));
    delete(&mut v, &["web-2"]);
    assert_eq!((v.cursor(), selected(&v)), (0, Some("db-0".into())));
    delete(&mut v, &["db-0"]);
    assert_eq!((v.cursor(), selected(&v)), (0, None));
    // Enter on an empty table emits nothing.
    let actions = v.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn marks_selection_and_enter() {
    let mut v = view();
    press(&mut v, ' ');
    press(&mut v, 'j');
    press(&mut v, 'j');
    v.handle_action(&Action::Key(Key::ctrl(' '))); // mark the range
    let sel = v.selection().unwrap();
    assert_eq!(sel.key.as_ref().map(|k| k.name.as_str()), Some("job-x"));
    let marked: Vec<_> = sel.marked.iter().map(|k| k.name.as_str()).collect();
    assert_eq!(marked, ["api-1", "db-0", "job-x"]);
    // Hidden (wide) columns are part of the selection.
    assert!(sel.columns.contains(&("STATUS".into(), "Completed".into())));
    assert!(sel.columns.contains(&("NODE".into(), "node-1".into())));
    v.handle_action(&Action::Key(Key::ctrl('\\')));
    assert!(v.marked().is_empty());
    let out = v.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
    let key = ObjectKey::new(gvr(), Some("default".into()), "job-x");
    assert_eq!(out, vec![Action::Select(key)]);
}

#[test]
fn unbound_keys_pass_up_but_bound_ones_do_not() {
    let mut v = view();
    let k = Key::ctrl('d');
    // ctrl-d is half-page-down in this keymap: consumed.
    assert_eq!(v.handle_action(&Action::Key(k)), vec![Action::Render]);
    assert_eq!(
        press(&mut v, 'x'),
        vec![Action::Key(Key::new(KeyCode::Char('x')))]
    );
}

#[test]
fn other_gvr_ignored_and_dim_on_reconnect() {
    let mut v = view();
    let other = Gvr::core("v1", "services");
    let actions = v.handle_action(&Action::TableDelta(other, Delta::reset(vec![])));
    assert!(actions.is_empty(), "{actions:?}");
    assert_eq!(v.visible_len(), 4);
    let reconnecting = ConnState::Reconnecting { attempt: 1 };
    v.handle_action(&Action::ViewConn(
        Gvr::core("v1", "services"),
        reconnecting.clone(),
    ));
    assert!(!v.dim, "another view's watch does not dim this one");
    v.handle_action(&Action::ViewConn(gvr(), reconnecting));
    assert!(v.dim);
    v.handle_action(&Action::ViewConn(gvr(), ConnState::Live));
    assert!(!v.dim);
}

#[test]
fn mouse_click_and_wheel() {
    let mut v = view();
    snapshot(&mut v, 60, 6);
    v.handle_mouse(&MouseInput::Click { col: 3, row: 3 });
    assert_eq!(v.cursor(), 2);
    v.handle_mouse(&MouseInput::Click { col: 3, row: 0 }); // header: ignored
    assert_eq!(v.cursor(), 2);
    let mut off = TableView::new(gvr(), Arc::new(Keymap::k9s()));
    let actions = off.handle_mouse(&MouseInput::ScrollDown);
    assert!(actions.is_empty(), "{actions:?}");
}

// ---- filter integration, themes, background jobs ----

use crate::jobs::Manual;
use ratatui::style::Color;

fn buffer(v: &mut TableView, w: u16, h: u16) -> ratatui::buffer::Buffer {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| v.draw(f, f.area())).unwrap();
    term.backend().buffer().clone()
}

fn labelled_row(name: &str, app: &str) -> Row {
    let mut r = row(name, "Running", 0, Health::Ok);
    std::sync::Arc::make_mut(&mut r.labels).insert("app".into(), app.into());
    r
}

#[test]
fn fuzzy_filter_ranks_the_tighter_match_first() {
    let mut v = view();
    v.handle_action(&Action::TableDelta(
        gvr(),
        Delta::upsert(vec![
            row("awxxexxb", "Running", 0, Health::Ok),
            row("web", "Running", 0, Health::Ok),
        ]),
    ));
    v.handle_action(&Action::SetFilter("~web".into()));
    // Alphabetical order would be the other way round.
    assert_eq!(v.visible_names(), ["web", "web-2", "awxxexxb"]);
}

#[test]
fn selector_filter_uses_row_labels() {
    let mut v = view();
    v.handle_action(&Action::TableDelta(
        gvr(),
        Delta::reset(vec![
            labelled_row("a", "web"),
            labelled_row("b", "db"),
            labelled_row("c", "web"),
        ]),
    ));
    // Bare `app=web` and `-l app=web` both work (k9s parity).
    for (filter, names) in [
        ("app=web", &["a", "c"][..]),
        ("-l app=db", &["b"]),
        ("-l app=web c", &["c"]),
    ] {
        v.handle_action(&Action::SetFilter(filter.into()));
        assert_eq!(v.visible_names(), names, "{filter}");
    }
}

#[test]
fn invalid_selector_reports_error_and_keeps_previous_filter() {
    let mut v = view();
    v.handle_action(&Action::SetFilter("web".into()));
    assert_eq!(v.visible_names(), ["web-2"]);
    let out = v.handle_action(&Action::SetFilter("-l app in (".into()));
    assert!(matches!(out.first(), Some(Action::Error(m)) if m.starts_with("filter:")));
    assert!(v.filter_error().is_some());
    assert_eq!(v.visible_names(), ["web-2"]);
    v.handle_action(&Action::SetFilter(String::new()));
    assert!(v.filter_error().is_none());
    assert_eq!(v.visible_len(), 4);
}

#[test]
fn a_skin_colours_the_header_and_rows_by_health() {
    let skin = k9rs_config::k9s::parse_skin(
        "t",
        "k9s:\n  body:\n    bgColor: '#282a36'\n  views:\n    table:\n      fgColor: '#f8f8f2'\n      bgColor: '#282a36'\n      cursorFgColor: black\n      cursorBgColor: aqua\n      header:\n        fgColor: '#ff79c6'\n  frame:\n    status:\n      errorColor: '#ff5555'\n      pendingColor: orange\n      completedColor: gray\n",
    )
    .unwrap()
    .value
    .k9s;
    let mut v = view().with_theme(Theme::from_skin(&skin));
    let buf = buffer(&mut v, 60, 5);
    let bg = Color::Rgb(0x28, 0x2a, 0x36);
    for (what, y, fg, bg) in [
        ("header", 0, Color::Rgb(0xff, 0x79, 0xc6), bg),
        ("cursor", 1, Color::Indexed(0), Color::Indexed(14)),
        ("pending", 2, Color::Rgb(255, 165, 0), bg),
        ("completed", 3, Color::Indexed(8), bg),
        ("ok", 4, Color::Rgb(0xf8, 0xf8, 0xf2), bg),
    ] {
        assert_eq!((buf[(0, y)].fg, buf[(0, y)].bg), (fg, bg), "{what}");
    }
}

fn big_view(exec: Arc<Manual>) -> TableView {
    let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
        .with_now("2026-01-01T00:00:00Z".parse().unwrap())
        .with_executor(exec)
        .with_async_threshold(3);
    v.handle_action(&Action::SetColumns(gvr(), cols()));
    v.handle_action(&Action::TableDelta(
        gvr(),
        Delta::reset(
            ["d", "b", "a", "c", "e"]
                .iter()
                .map(|n| row(n, "Running", 0, Health::Ok))
                .collect::<Vec<_>>(),
        ),
    ));
    v
}

#[test]
fn large_tables_filter_in_the_background_latest_wins() {
    let exec = Arc::new(Manual::new());
    let mut v = big_view(exec.clone());
    // Nothing shown until the job runs.
    assert!(v.is_busy());
    assert_eq!(v.visible_len(), 0);
    exec.run_all();
    v.handle_action(&Action::Tick);
    assert_eq!(v.visible_names(), ["a", "b", "c", "d", "e"]);
    assert!(!v.is_busy());

    // Two filters typed quickly: only the newest result is applied, even if
    // the older job finishes last.
    v.handle_action(&Action::SetFilter("default a ".into()));
    v.handle_action(&Action::SetFilter("default e ".into()));
    assert_eq!(exec.pending(), 2);
    assert_eq!(v.visible_len(), 5, "old order stays while computing");
    exec.run_newest_first();
    v.handle_action(&Action::Tick);
    assert_eq!(v.visible_names(), ["e"]);
}

/// The frame's title is read before the view is drawn.
#[test]
fn a_finished_job_shows_in_the_title_of_the_same_frame() {
    let exec = Arc::new(Manual::new());
    let mut v = big_view(exec.clone());
    exec.run_all();
    v.refresh();
    let title = v.frame_title(&Theme::default()).expect("title");
    assert!(title.to_string().contains("[5]"), "{title}");
}

#[test]
fn shrinking_below_threshold_goes_synchronous_and_cancels_jobs() {
    let exec = Arc::new(Manual::new());
    let mut v = big_view(exec.clone());
    exec.run_all();
    v.handle_action(&Action::Tick);
    v.handle_action(&Action::SetFilter("default a ".into())); // job queued
    let keys = ["a", "b", "c"]
        .map(|n| ObjectKey::new(gvr(), Some("default".into()), n))
        .to_vec();
    v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(keys)));
    exec.run_all();
    v.handle_action(&Action::Tick);
    assert!(!v.is_busy());
    // The queued job, which still saw "a", did not clobber the newer result.
    assert!(v.visible_names().is_empty(), "{:?}", v.visible_names());
}

#[test]
fn age_column_widens_on_tick() {
    let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
        .with_now("2000-01-01T00:00:01Z".parse().unwrap())
        .with_clock(|| "2000-01-01T00:05:30Z".parse().unwrap());
    v.handle_action(&Action::SetColumns(
        gvr(),
        vec![
            ColumnSpec::text("NAME"),
            ColumnSpec {
                name: "A".into(),
                wide: false,
                align: Align::Right,
                kind: ColumnKind::Timestamp,
            },
        ],
    ));
    let ts: Timestamp = "2000-01-01T00:00:00Z".parse().unwrap();
    let mut r = row("x", "", 0, Health::Ok);
    r.cells = vec![CellValue::Text("x".into()), CellValue::Timestamp(ts)];
    v.handle_action(&Action::TableDelta(gvr(), Delta::reset(vec![r])));
    snapshot(&mut v, 40, 4); // sets the page size
    let before = v.state.natural_width(1).unwrap();
    // Tick moves the clock on a day: "1s" becomes "5m30s".
    v.handle_action(&Action::Tick);
    let after = v.state.natural_width(1).unwrap();
    assert!(after > before, "{before} -> {after}");
    assert!(snapshot(&mut v, 40, 4).contains("5m30s"));
}

/// Ascending and descending order of rows `r1..r3` for one column kind.
fn typed_case(kind: ColumnKind, values: [CellValue; 3], asc: [&str; 3], desc: [&str; 3]) {
    let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
        .with_now("2026-01-01T00:00:00Z".parse().unwrap());
    v.handle_action(&Action::SetColumns(
        gvr(),
        vec![
            ColumnSpec::text("NAME"),
            ColumnSpec {
                name: "V".into(),
                wide: false,
                align: Align::Right,
                kind,
            },
        ],
    ));
    let rows = ["r1", "r2", "r3"]
        .into_iter()
        .zip(values)
        .map(|(n, val)| {
            let mut r = row(n, "", 0, Health::Ok);
            r.cells = vec![CellValue::Text(n.into()), val];
            r
        })
        .collect::<Vec<_>>();
    v.handle_action(&Action::TableDelta(gvr(), Delta::reset(rows)));
    // Column 1 is the typed one: move the cursor there and sort by it.
    v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
    press(&mut v, 'O');
    assert_eq!(v.visible_names(), asc, "{kind:?} ascending");
    press(&mut v, 'O');
    assert_eq!(v.visible_names(), desc, "{kind:?} descending");
}

fn shift_key(code: KeyCode) -> Key {
    Key {
        code,
        ctrl: false,
        alt: false,
        shift: true,
    }
}

#[test]
fn shift_o_sorts_by_every_column_kind() {
    use k9rs_core::{Quantity, SignedDuration};
    let ts = |s: &str| CellValue::Timestamp(s.parse().unwrap());
    typed_case(
        ColumnKind::Text,
        [
            CellValue::Text("b".into()),
            CellValue::Text("A".into()),
            CellValue::Text("c".into()),
        ],
        ["r2", "r1", "r3"],
        ["r3", "r1", "r2"],
    );
    typed_case(
        ColumnKind::Int,
        [CellValue::Int(10), CellValue::Int(-2), CellValue::Int(3)],
        ["r2", "r3", "r1"],
        ["r1", "r3", "r2"],
    );
    typed_case(
        ColumnKind::Quantity,
        [
            CellValue::Quantity(Quantity::from_units(1024)),
            CellValue::Quantity(Quantity::from_units(1)),
            CellValue::Quantity(Quantity::from_units(1_000_000)),
        ],
        ["r2", "r1", "r3"],
        ["r3", "r1", "r2"],
    );
    typed_case(
        ColumnKind::Cpu,
        [
            CellValue::Cpu(Quantity::from_milli(500)),
            CellValue::Cpu(Quantity::from_milli(2000)),
            CellValue::Cpu(Quantity::from_milli(100)),
        ],
        ["r3", "r1", "r2"],
        ["r2", "r1", "r3"],
    );
    typed_case(
        ColumnKind::Memory,
        [
            CellValue::Memory(Quantity::from_units(512 << 20)),
            CellValue::Memory(Quantity::from_units(4 << 30)),
            CellValue::Memory(Quantity::from_units(64 << 20)),
        ],
        ["r3", "r1", "r2"],
        ["r2", "r1", "r3"],
    );
    typed_case(
        ColumnKind::Timestamp,
        [
            ts("2026-03-01T00:00:00Z"),
            ts("2025-12-31T00:00:00Z"),
            ts("2026-01-15T00:00:00Z"),
        ],
        ["r2", "r3", "r1"],
        ["r1", "r3", "r2"],
    );
    typed_case(
        ColumnKind::Duration,
        [
            CellValue::Duration(SignedDuration::from_secs(3600)),
            CellValue::Duration(SignedDuration::from_secs(60)),
            CellValue::Duration(SignedDuration::from_secs(86400)),
        ],
        ["r2", "r1", "r3"],
        ["r3", "r1", "r2"],
    );
    typed_case(
        ColumnKind::Percent,
        [
            CellValue::Percent(50.0),
            CellValue::Percent(7.5),
            CellValue::Percent(99.9),
        ],
        ["r2", "r1", "r3"],
        ["r3", "r1", "r2"],
    );
    // Bool has two values: ties fall back to (namespace, name) order.
    typed_case(
        ColumnKind::Bool,
        [
            CellValue::Bool(true),
            CellValue::Bool(false),
            CellValue::Bool(false),
        ],
        ["r2", "r3", "r1"],
        ["r1", "r2", "r3"],
    );
}

#[test]
fn missing_values_sort_last_in_both_directions() {
    let mut v = view();
    v.handle_action(&Action::TableDelta(
        gvr(),
        Delta::upsert([{
            let mut r = row("gap", "", 0, Health::Ok);
            r.cells[3] = CellValue::Missing;
            r
        }]),
    ));
    // RESTARTS is column 3.
    v.sort = Some(SortIndicator {
        column: 3,
        dir: SortDir::Asc,
    });
    v.rebuild(false);
    assert_eq!(v.visible_names().last(), Some(&"gap"));
    v.sort = Some(SortIndicator {
        column: 3,
        dir: SortDir::Desc,
    });
    v.rebuild(false);
    assert_eq!(v.visible_names().last(), Some(&"gap"));
}

#[test]
fn column_keys_move_the_cursor_and_wrap() {
    let mut v = view();
    // Sorted by NAME, so the cursor starts on NAME (1).
    assert_eq!(v.selected_column, 1);
    let out = v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
    assert_eq!(v.selected_column, 2);
    assert!(matches!(out.as_slice(), [Action::Status(s)] if s == "column STATUS"));
    // NODE (4) is wide and hidden: RESTARTS (3) wraps to NAMESPACE (0).
    v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
    v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
    assert_eq!(v.selected_column, 0, "wraps past RESTARTS to NAMESPACE");
    v.handle_action(&Action::Key(shift_key(KeyCode::Left)));
    assert_eq!(v.selected_column, 3, "wraps before NAMESPACE to RESTARTS");
    // Wide mode makes NODE reachable.
    press(&mut v, 'w');
    v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
    assert_eq!(v.selected_column, 4);
}

#[test]
fn selection_follows_the_sort_and_leaves_hidden_columns() {
    let mut v = view();
    v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
    press(&mut v, 'O');
    assert_eq!(v.sort(), Some((2, SortDir::Asc)));
    // Shift-S moves the cursor onto the column it sorted by.
    press(&mut v, 'N');
    assert_eq!(v.selected_column, 1);
    // Select the wide NODE column, then hide wide columns again: the cursor
    // must land on a visible column (the sort column, here NAME).
    press(&mut v, 'w');
    v.selected_column = 4;
    press(&mut v, 'w');
    assert!(v.visible_columns().contains(&v.selected_column));
    assert_eq!(v.selected_column, 1);
}
