use super::ingest::is_clean;
use super::keys::HSCROLL_STEP;
use super::save::SAVED_MARK;
use super::*;
use crate::component::Component;
use k9rs_core::{Action, Key, KeyCode};
use k9rs_testkit::render_to_string;
use ratatui::style::Style;

fn line(src: &str, text: &str) -> LogLine {
    LogLine {
        source: src.into(),
        ts: None,
        text: text.into(),
    }
}

fn cfg(buffer: usize) -> LogViewConfig {
    LogViewConfig {
        title: "default/web".into(),
        namespace: "default".into(),
        pod: "web".into(),
        buffer,
        utc: true,
        ..LogViewConfig::default()
    }
}

fn view(buffer: usize, n: usize) -> LogView {
    let mut v = LogView::new(cfg(buffer));
    for i in 0..n {
        v.push(line("web/app", &format!("line {i}")));
    }
    v
}

fn key(v: &mut LogView, c: char) {
    v.handle_action(&Action::Key(Key::new(KeyCode::Char(c))));
}

fn special(v: &mut LogView, code: KeyCode) {
    v.handle_action(&Action::Key(Key::new(code)));
}

fn draw(v: &mut LogView, w: u16, h: u16) -> String {
    render_to_string(w, h, |f| v.draw(f, f.area()))
}

#[test]
fn a_jaq_expression_rewrites_and_hides_lines() {
    let line = |text: &str| LogLine {
        source: "a".into(),
        ts: None,
        text: text.into(),
    };
    let mut v = LogView::new(LogViewConfig::default());
    v.push_many([
        line(r#"{"level":"info","msg":"up"}"#),
        line("plain text"),
        line(r#"{"level":"error","msg":"down"}"#),
    ]);
    v.set_jaq(r#"select(.level == "error") | .msg"#).unwrap();
    v.poll_jaq(Duration::from_secs(10));
    assert_eq!(v.visible_text(true), "down\n");
    // New lines go through it too, and the raw buffer is untouched.
    v.push_many([line(r#"{"level":"error","msg":"again"}"#)]);
    v.poll_jaq(Duration::from_secs(10));
    assert_eq!(v.visible_text(true), "down\nagain\n");
    assert_eq!(v.visible_text(false).lines().count(), 4);
    // A bad expression is reported and changes nothing.
    assert!(v.set_jaq("nope(").is_err());
    assert_eq!(v.shown_count(), 2);
    v.set_jaq("").unwrap();
    assert_eq!(v.shown_count(), 4);
}

#[test]
fn a_slow_jaq_expression_does_not_block_and_is_switched_off() {
    let numbers = (0..2000).map(|n| n.to_string()).collect::<Vec<_>>();
    let line = LogLine {
        source: "a".into(),
        ts: None,
        text: format!(r#"{{"a":[{}]}}"#, numbers.join(",")),
    };
    let mut v = LogView::new(LogViewConfig::default());
    v.push(line.clone());
    // 8e9 additions: far longer than anyone waits.
    let slow =
        ".a as $a | reduce $a[] as $x (0; reduce $a[] as $y (.; reduce $a[] as $z (.; . + 1)))";
    let started = Instant::now();
    v.set_jaq(slow).unwrap();
    // Neither new lines nor redraws wait for it.
    v.push(line);
    draw(&mut v, 80, 5);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(v.jaq_expr().is_some());
    assert_eq!(v.shown_count(), 0, "no results yet");
    v.jaq_budget = Duration::ZERO;
    v.handle_action(&Action::Tick);
    assert_eq!(v.jaq_expr(), None);
    assert_eq!(v.shown_count(), 2, "the raw lines are back");
    assert!(draw(&mut v, 80, 5).contains("too slow"));
}

#[test]
fn ring_overflow_is_counted_and_shown() {
    let mut v = view(3, 10);
    assert_eq!(v.len(), 3);
    assert_eq!(v.dropped(), 7);
    assert_eq!(
        v.lines().collect::<Vec<_>>(),
        ["line 7", "line 8", "line 9"]
    );
    let s = draw(&mut v, 80, 5);
    assert!(s.contains("7 lines dropped"), "{s}");
    assert!(s.contains("line 9"), "{s}");
}

#[test]
fn follow_pins_to_newest_and_up_pauses() {
    let mut v = view(100, 20);
    let s = draw(&mut v, 40, 6); // 5 body rows
    assert!(s.contains("line 19") && !s.contains("line 14"), "{s}");
    assert!(s.contains("[FOLLOW]"));
    special(&mut v, KeyCode::Up);
    assert!(!v.is_following());
    let s = draw(&mut v, 40, 6);
    assert!(s.contains("[PAUSED]") && s.contains("line 14"), "{s}");
    // New lines do not move a paused view.
    v.push(line("web/app", "line 20"));
    let s2 = draw(&mut v, 40, 6);
    assert!(!s2.contains("line 20"), "{s2}");
    // End resumes.
    special(&mut v, KeyCode::End);
    assert!(v.is_following());
    assert!(draw(&mut v, 40, 6).contains("line 20"));
    // `f` toggles.
    key(&mut v, 'f');
    assert!(!v.is_following());
    key(&mut v, 'f');
    assert!(v.is_following());
}

#[test]
fn paused_view_keeps_its_content_when_lines_drop() {
    let mut v = view(10, 10);
    draw(&mut v, 40, 4);
    special(&mut v, KeyCode::Home);
    assert!(draw(&mut v, 40, 4).contains("line 0"));
    v.push(line("s", "line 10")); // drops "line 0"
    let s = draw(&mut v, 40, 4);
    assert!(s.contains("line 1") && !s.contains("line 0 "), "{s}");
}

#[test]
fn wrap_and_horizontal_scroll() {
    let mut v = LogView::new(cfg(10));
    v.push(line("s", "0123456789abcdefghij"));
    let s = draw(&mut v, 10, 4);
    assert!(s.starts_with("0123456789"), "{s}");
    assert!(!s.contains("abcdefghij\n"));
    key(&mut v, 'w');
    assert!(v.is_wrapped());
    let s = draw(&mut v, 10, 4);
    let rows: Vec<&str> = s.lines().collect();
    assert_eq!(rows[0], "0123456789");
    assert_eq!(rows[1], "abcdefghij");
    key(&mut v, 'w');
    special(&mut v, KeyCode::Right);
    let s = draw(&mut v, 10, 4);
    assert!(s.starts_with("89abcdefgh"), "{s}");
    special(&mut v, KeyCode::Left);
    assert!(draw(&mut v, 10, 4).starts_with("0123456789"));
}

#[test]
fn timestamps_toggle_utc() {
    let mut v = LogView::new(cfg(10));
    v.push(LogLine {
        source: "s".into(),
        ts: Some(ts_from_secs(1_700_000_000)),
        text: "hello".into(),
    });
    assert!(!draw(&mut v, 60, 3).contains("2023"));
    key(&mut v, 't');
    assert!(v.shows_time());
    let s = draw(&mut v, 60, 3);
    assert!(s.starts_with("2023-11-14 22:13:20.000 hello"), "{s}");
    assert!(s.contains("ts:utc"));
    key(&mut v, 'T');
    assert!(draw(&mut v, 60, 3).contains("ts:local"));
}

#[test]
fn search_highlights_and_navigates() {
    let mut v = LogView::new(cfg(100));
    for i in 0..30 {
        let t = if i % 10 == 5 { "ERROR boom" } else { "ok" };
        v.push(line("s", &format!("{i} {t}")));
    }
    draw(&mut v, 40, 6);
    v.handle_action(&Action::SetFilter("error".into()));
    assert_eq!(v.match_count(), 3);
    assert!(!v.is_following());
    let s = draw(&mut v, 40, 6);
    assert!(s.contains("25 ERROR boom"), "{s}");
    assert!(draw(&mut v, 100, 6).contains("/error (3)"));
    // The highlighted cells carry the match style.
    let hits = {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 6)).unwrap();
        t.draw(|f| v.draw(f, f.area())).unwrap();
        let buf = t.backend().buffer().clone();
        let theme = Theme::default();
        (0..6u16)
            .flat_map(|y| (0..40u16).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                buf[(x, y)].style().bg == theme.match_current.bg
                    && buf[(x, y)].style().fg == theme.match_current.fg
                    && theme.match_current != Style::default()
            })
            .count()
    };
    assert_eq!(hits, 5, "ERROR is highlighted as the current match");
    key(&mut v, 'n');
    assert!(draw(&mut v, 40, 6).contains("5 ERROR boom")); // wrapped around
    key(&mut v, 'n');
    assert!(draw(&mut v, 40, 6).contains("15 ERROR boom"));
    key(&mut v, 'N');
    assert!(draw(&mut v, 40, 6).contains("5 ERROR boom"));
    // Smart case: an upper-case needle is case-sensitive.
    v.handle_action(&Action::SetFilter("error".into()));
    v.handle_action(&Action::SetFilter("Error".into()));
    assert_eq!(v.match_count(), 0);
    v.handle_action(&Action::SetFilter(String::new()));
    assert!(!draw(&mut v, 40, 6).contains("/Error"));
}

#[test]
fn clear_empties_and_resets_dropped() {
    let mut v = view(2, 5);
    assert_eq!(v.dropped(), 3);
    key(&mut v, 'c');
    assert!(v.is_empty());
    assert_eq!(v.dropped(), 0);
    v.push(line("s", "fresh"));
    assert!(draw(&mut v, 40, 3).contains("fresh"));
}

#[test]
fn save_writes_file_and_reports_path() {
    let dir = std::env::temp_dir().join(format!("k9rs-log-test-{}", std::process::id()));
    let mut c = cfg(10);
    c.save_dir = dir.clone();
    let mut v = LogView::new(c);
    v.now = || ts_from_secs(1_700_000_000);
    v.push(LogLine {
        source: "s".into(),
        ts: Some(ts_from_secs(1_700_000_000)),
        text: "saved me".into(),
    });
    let out = v.handle_action(&Action::Key(Key::new(KeyCode::Char('s'))));
    let Some(Action::Status(msg)) = out.first() else {
        panic!("{out:?}")
    };
    let path = dir.join("default_web_20231114T221320Z.log");
    assert!(msg.contains(path.to_str().unwrap()), "{msg}");
    let body = std::fs::read_to_string(&path).unwrap();
    assert_eq!(body, "2023-11-14T22:13:20Z saved me\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// SEC-3: saved logs are private, and neither a file nor a symlink already
/// at the (predictable) name is written to.
#[cfg(unix)]
#[test]
fn saved_logs_are_private_and_never_written_over_or_through() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let dir = std::env::temp_dir().join(format!("k9rs-log-private-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("victim");
    std::fs::write(&victim, "mine").unwrap();
    symlink(&victim, dir.join("default_web_20231114T221320Z.log")).unwrap();
    let mut v = LogView::new(cfg(10));
    v.now = || ts_from_secs(1_700_000_000);
    v.push(line("s", "token=abc"));
    let first = v.save_to(&dir).unwrap();
    let second = v.save_to(&dir).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "mine");
    assert!(
        first.ends_with("default_web_20231114T221320Z_2.log"),
        "{first:?}"
    );
    assert_ne!(first, second);
    let mode = std::fs::metadata(&first).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ansi_is_stripped() {
    assert_eq!(strip_ansi("\x1b[31mred\x1b[0m plain"), "red plain");
    assert_eq!(strip_ansi("a\x1b]0;title\x07b"), "ab");
    assert_eq!(
        strip_ansi("a\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\"),
        "alink"
    );
    assert_eq!(strip_ansi("tab\there\r"), "tab    here");
    let mut v = LogView::new(cfg(5));
    v.push(line("s", "\x1b[1;32mgreen\x1b[0m"));
    let s = draw(&mut v, 20, 3);
    assert!(s.starts_with("green") && !s.contains('\x1b'), "{s}");
}

#[test]
fn c1_bidi_and_zero_width_characters_do_not_survive() {
    let out = strip_ansi("a\u{9b}31mb\u{202e}c");
    assert_eq!(out, "a31mb<U+202E>c");
    for c in [
        '\u{80}', '\u{9b}', '\u{9f}', '\u{61c}', '\u{200b}', '\u{200f}', '\u{202a}', '\u{202e}',
        '\u{2066}', '\u{2069}', '\u{feff}',
    ] {
        assert!(!is_clean(&format!("é{c}")), "{c:?}");
    }
    assert!(is_clean("héllo — 日本語 [ok]"));
    let mut v = LogView::new(cfg(5));
    v.push(line("s", "x\u{9b}y\u{202e}z"));
    assert_eq!(v.visible_text(false), "xy<U+202E>z\n");
}

#[test]
fn tick_requests_render_only_when_dirty() {
    let mut v = view(10, 1);
    assert_eq!(v.handle_action(&Action::Tick), vec![Action::Render]);
    let actions = v.handle_action(&Action::Tick);
    assert!(actions.is_empty(), "{actions:?}");
    v.push(line("s", "x"));
    assert_eq!(v.handle_action(&Action::Tick), vec![Action::Render]);
}

#[test]
fn status_shows_connection_state_and_time_window() {
    let mut v = view(10, 1);
    v.set_window_label("5m");
    v.set_status(LogStatus::Reconnecting { attempt: 3 });
    let s = draw(&mut v, 100, 3);
    assert!(s.contains("(5m)"), "{s}");
    assert!(s.contains("reconnecting (attempt 3)"), "{s}");
    v.set_status(LogStatus::Ended {
        reason: "pod is gone".into(),
    });
    assert!(draw(&mut v, 100, 3).contains("ended: pod is gone"));
}

const RECORDS: [&str; 4] = [
    r#"{"ts":"2026-12-21T10:00:00Z","level":"info","msg":"listening","port":8080}"#,
    r#"{"time":"2026-12-21T10:00:01Z","lvl":"warn","message":"slow request","latency_ms":912}"#,
    r#"{"@timestamp":"2026-12-21T10:00:02Z","log":{"level":"error"},"msg":"db down","req":{"id":"abc"}}"#,
    "plain text line that is not JSON",
];

fn json_view() -> LogView {
    let mut v = LogView::new(cfg(100));
    for r in RECORDS {
        v.push(line("web/app", r));
    }
    v
}

#[test]
fn json_records_render_pretty_and_plain_lines_stay_raw() {
    let mut v = json_view();
    let s = draw(&mut v, 100, 6);
    assert!(
        s.contains("2026-12-21T10:00:00Z INFO  listening port=8080"),
        "{s}"
    );
    assert!(s.contains("plain text line that is not JSON"), "{s}");
    assert!(!s.contains(r#"{"ts""#) && !s.contains(r#""msg""#), "{s}");
    assert!(s.contains("[json]"), "{s}");
    key(&mut v, 'J');
    let raw = draw(&mut v, 100, 6);
    assert!(raw.contains(r#"{"ts":"2026-12-21T10:00:00Z""#), "{raw}");
    assert!(!raw.contains("[json]"));
    key(&mut v, 'J');
    assert!(draw(&mut v, 100, 6).contains("listening port=8080"));
}

#[test]
fn level_filter_cycles_and_hides_lower_levels() {
    let mut v = json_view();
    key(&mut v, 'L');
    assert_eq!(v.level_filter(), LevelFilter::WarnUp);
    let s = draw(&mut v, 100, 6);
    assert!(!s.contains("listening"), "{s}");
    assert!(s.contains("slow request") && s.contains("db down"), "{s}");
    assert!(s.contains("level:warn+"), "{s}");
    assert!(s.contains("plain text line"), "unlevelled lines stay: {s}");
    key(&mut v, 'L');
    let s = draw(&mut v, 100, 6);
    assert!(!s.contains("slow request") && s.contains("db down"), "{s}");
    key(&mut v, 'L');
    assert!(draw(&mut v, 100, 6).contains("listening"));
}

#[test]
fn field_query_filters_json_records() {
    let mut v = json_view();
    v.handle_action(&Action::SetFilter("req.id=ABC".into()));
    assert_eq!(v.match_count(), 1);
    assert_eq!(v.shown_count(), 1);
    let s = draw(&mut v, 100, 6);
    assert!(s.contains("db down") && !s.contains("listening"), "{s}");
    // Regex clause plus a text clause. Field names are exact: the slow
    // record uses `message`, not `msg`, so only the db record matches here.
    v.handle_action(&Action::SetFilter("msg~down|slow".into()));
    assert_eq!(v.shown_count(), 1);
    v.handle_action(&Action::SetFilter("message~slow latency_ms~^9".into()));
    assert_eq!(v.shown_count(), 1);
    v.handle_action(&Action::SetFilter("message~slow db".into()));
    assert_eq!(v.shown_count(), 0, "text clause must also hold");
    // Raw mode ignores field clauses: nothing is hidden by them.
    key(&mut v, 'J');
    v.handle_action(&Action::SetFilter("req.id=abc".into()));
    assert_eq!(v.shown_count(), 4);
    key(&mut v, 'J');
    assert_eq!(v.shown_count(), 1);
    v.handle_action(&Action::SetFilter(String::new()));
    assert_eq!(v.shown_count(), 4);
}

#[test]
fn the_source_prefix_toggles_and_is_coloured_by_source() {
    let theme = Theme::default();
    // Different names spread over the palette (not all one colour).
    let distinct: std::collections::BTreeSet<String> = (0..24)
        .map(|i| format!("{:?}", source_style(&theme, &format!("pod-{i}/c"))))
        .collect();
    assert!(distinct.len() > 1, "{distinct:?}");
    let mut v = view(10, 1);
    assert!(!draw(&mut v, 40, 3).contains("[web/app]"));
    key(&mut v, 'p');
    assert!(draw(&mut v, 40, 3).starts_with("[web/app] line 0"));
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 3)).unwrap();
    t.draw(|f| v.draw(f, f.area())).unwrap();
    let buf = t.backend().buffer().clone();
    assert_eq!(buf[(0, 0)].style().fg, source_style(&theme, "web/app").fg);
}

#[test]
fn muting_a_source_hides_its_lines_and_the_list_toggles_it() {
    let mut v = LogView::new(cfg(10));
    v.push(line("web/app", "from web"));
    v.push(line("db/app", "from db"));
    // `P` opens the list; the first source is under the cursor.
    key(&mut v, 'P');
    let s = draw(&mut v, 60, 4);
    assert!(s.contains("[x] web/app") && s.contains("[x] db/app"), "{s}");
    // space mutes web/app, then j moves to db/app and esc closes the list.
    special(&mut v, KeyCode::Char(' '));
    special(&mut v, KeyCode::Down);
    special(&mut v, KeyCode::Esc);
    let s = draw(&mut v, 60, 4);
    assert!(!s.contains("from web") && s.contains("from db"), "{s}");
    assert!(s.contains("muted:1"), "{s}");
    assert_eq!(v.visible_text(true), "from db\n");
    assert_eq!(v.visible_text(false), "from web\nfrom db\n");
    // Unmute through the API.
    assert!(!v.set_source_muted("web/app", false));
    assert!(draw(&mut v, 60, 4).contains("from web"));
}

#[test]
fn pipe_key_emits_command_and_visible_text_respects_filters() {
    let mut v = json_view();
    let out = v.handle_action(&Action::Key(Key::new(KeyCode::Char('|'))));
    assert_eq!(out, vec![Action::Command(PIPE_COMMAND.into())]);
    key(&mut v, 'L');
    key(&mut v, 'L');
    let filtered = v.visible_text(true);
    assert_eq!(filtered.lines().count(), 2, "{filtered}");
    assert!(filtered.contains("db down") && !filtered.contains("listening"));
    assert!(v.visible_text(false).contains("listening"));
}

#[test]
fn a_query_with_an_equals_sign_is_text_not_labels() {
    let mut v = view(100, 0);
    v.push(line("p", "starting app=web ok"));
    v.push(line("p", "unrelated"));
    v.set_query("app=web");
    assert_eq!(v.match_count(), 1);
    v.set_query("!app=web");
    assert_eq!(v.match_count(), 1);
    v.set_query("-l app=web");
    assert_eq!(v.match_count(), 0);
}

#[test]
fn scrolling_steps_over_hidden_lines() {
    let mut v = view(100, 0);
    for i in 0..40 {
        let src = if i % 2 == 0 { "a" } else { "b" };
        v.push(line(src, &format!("line-{i:02}")));
    }
    v.set_source_muted("b", true);
    let top = |v: &mut LogView| draw(v, 60, 12).lines().next().unwrap().to_owned();
    let pinned = top(&mut v);
    // Each key press moves by one shown line, not by one hidden one.
    let number = |s: &str| s.trim_end()[5..].parse::<u32>().unwrap();
    for step in 1..=2 {
        special(&mut v, KeyCode::Up);
        assert_eq!(number(&top(&mut v)), number(&pinned) - 2 * step);
    }
    for _ in 0..30 {
        special(&mut v, KeyCode::Down);
    }
    assert!(draw(&mut v, 60, 12).contains("line-38"));
}

#[test]
fn a_mark_survives_filters_and_is_saved_but_not_piped() {
    let mut v = view(100, 0);
    v.push(line("a", "before"));
    key(&mut v, 'm');
    v.push(line("a", "after"));
    v.set_source_muted("a", true);
    assert_eq!(v.shown_count(), 1);
    assert!(draw(&mut v, 20, 5).contains("----------------"));
    v.set_source_muted("a", false);
    assert_eq!(v.visible_text(true), "before\nafter\n");
    let dir = std::env::temp_dir().join(format!("k9rs-mark-test-{}", std::process::id()));
    let saved = std::fs::read_to_string(v.save_to(&dir).unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        saved.contains(&format!("before\n{SAVED_MARK}\n")),
        "{saved}"
    );
}

#[test]
fn shift_k_toggles_the_column_lock() {
    let mut v = view(10, 0);
    let locked = v.cfg.column_lock;
    key(&mut v, 'K');
    assert_eq!(v.cfg.column_lock, !locked);
}

#[test]
fn new_lines_reset_the_column_unless_it_is_locked() {
    for (locked, expected) in [(true, HSCROLL_STEP), (false, 0)] {
        let mut c = cfg(10);
        c.column_lock = locked;
        let mut v = LogView::new(c);
        v.push(line("web/app", "a long line"));
        key(&mut v, 'l');
        assert_eq!(v.hscroll, HSCROLL_STEP);
        v.push(line("web/app", "another"));
        assert_eq!(v.hscroll, expected, "locked: {locked}");
    }
}
