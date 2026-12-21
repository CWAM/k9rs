//! [`Root`]: the TUI root component. Wraps the tui [`Shell`], applies
//! controller UI commands, and turns row-level keys into controller messages.
//!
//! The tui's table does not expose its cursor, so row keys (`y` yaml, `d`
//! describe, `l`/`p` logs, `x` decode, `c` copy) are implemented by forwarding
//! `Enter` to the shell and rewriting the `drill …` command the table answers
//! with into a [`CtlMsg::Select`] carrying the intent. Copy never leaves the
//! root: it needs the clipboard, not the cluster.

use std::sync::Arc;

use k9rs_core::{Action, Key, KeyCode};
use k9rs_tui::chrome::ChromeOptions;
use k9rs_tui::syntax::{Language, SyntaxHighlighter};
use k9rs_tui::table_view::parse_drill;
use k9rs_tui::{Component, DetailView, Keymap, Shell, TableView, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::clipboard::{Clipboard, Method};
use crate::logs::{SharedLogView, Window};
use crate::msg::{CtlMsg, Intent, UiCmd};
use crate::terminal_title::TerminalTitle;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Table,
    Detail,
    Log,
}

/// What the root remembers about each view on the stack.
struct Entry {
    kind: Kind,
    /// Crumb title of a detail view (kept when its text is replaced).
    title: String,
    /// Text of a detail view (what `c` copies).
    text: Option<String>,
}

impl Entry {
    fn table() -> Self {
        Self {
            kind: Kind::Table,
            title: String::new(),
            text: None,
        }
    }
}

/// The object name in a row key (`ns/name` or `name`). Keys of the built-in
/// tables may themselves be `/` (the help view), which is kept whole.
fn row_name(key: &str) -> &str {
    key.rsplit_once('/')
        .map(|(_, n)| n)
        .filter(|n| !n.is_empty())
        .unwrap_or(key)
}

/// See the module docs.
pub struct Root {
    shell: Shell,
    entries: Vec<Entry>,
    fresh: bool,
    ctl: UnboundedSender<CtlMsg>,
    ui_rx: UnboundedReceiver<UiCmd>,
    table_map: Arc<Keymap>,
    detail_map: Arc<Keymap>,
    theme: Theme,
    chrome: ChromeOptions,
    mouse: bool,
    intent: Option<Intent>,
    title: Option<TerminalTitle>,
    clipboard: Option<Box<dyn Clipboard>>,
}

impl Root {
    /// A root showing a "connecting" placeholder until the controller pushes views.
    pub fn new(
        ctl: UnboundedSender<CtlMsg>,
        ui_rx: UnboundedReceiver<UiCmd>,
        theme: Theme,
        mouse: bool,
    ) -> Self {
        let table_map = Arc::new(Keymap::k9s());
        let detail_map = Arc::new(Keymap::detail());
        let mut shell = Shell::new(table_map.clone(), theme.clone());
        shell.push(Box::new(
            DetailView::new("k9rs", "Connecting…\n\nq quits", detail_map.clone())
                .with_theme(theme.clone()),
        ));
        Self {
            shell,
            entries: vec![Entry {
                kind: Kind::Detail,
                title: "k9rs".into(),
                text: None,
            }],
            fresh: false,
            ctl,
            ui_rx,
            table_map,
            detail_map,
            theme,
            chrome: ChromeOptions::default(),
            mouse,
            intent: None,
            title: None,
            clipboard: None,
        }
    }

    /// `--headless` / `--logoless`.
    #[must_use]
    pub fn with_chrome(mut self, chrome: ChromeOptions) -> Self {
        self.shell = self.shell.with_options(chrome);
        self.chrome = chrome;
        self
    }

    /// Keep the terminal title in step with the context and namespace.
    #[must_use]
    pub fn with_terminal_title(mut self, title: TerminalTitle) -> Self {
        self.title = Some(title);
        self
    }

    /// The clipboard `c` copies to.
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: Box<dyn Clipboard>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    /// Titles of the views (tests).
    pub fn depth(&self) -> usize {
        self.shell.depth()
    }

    /// Draw-ready text of the whole screen is the shell's; this is its header
    /// as the user sees it (tests).
    pub fn header(&self) -> &k9rs_tui::chrome::HeaderInfo {
        &self.shell.header.info
    }

    fn push(&mut self, entry: Entry, view: Box<dyn Component>) {
        if self.fresh {
            // The header (session info, connection badge) outlives the views.
            let header = self.shell.header.clone();
            self.shell =
                Shell::new(self.table_map.clone(), self.theme.clone()).with_options(self.chrome);
            self.shell.header = header;
            self.entries.clear();
            self.fresh = false;
        }
        self.shell.push(view);
        self.entries.push(entry);
    }

    fn detail_view(&self, title: &str, text: &str) -> DetailView {
        let mut v =
            DetailView::new(title, text, self.detail_map.clone()).with_theme(self.theme.clone());
        if let Some(h) = SyntaxHighlighter::new(Language::detect(text), &self.theme) {
            v = v.with_highlighter(Box::new(h));
        }
        v
    }

    fn drain_ui(&mut self) {
        while let Ok(cmd) = self.ui_rx.try_recv() {
            match cmd {
                UiCmd::PushTable { gvr, title } => {
                    let v = TableView::new(gvr, self.table_map.clone())
                        .with_title(title)
                        .with_theme(self.theme.clone())
                        .with_mouse(self.mouse);
                    self.push(Entry::table(), Box::new(v));
                }
                UiCmd::PushDetail { title, text } => {
                    let v = self.detail_view(&title, &text);
                    let entry = Entry {
                        kind: Kind::Detail,
                        title,
                        text: Some(text),
                    };
                    self.push(entry, Box::new(v));
                }
                UiCmd::PushLog(log) => {
                    let entry = Entry {
                        kind: Kind::Log,
                        title: String::new(),
                        text: None,
                    };
                    self.push(entry, Box::new(SharedLogView(log)));
                }
                UiCmd::SetDetailText(text) => {
                    // The shell owns the view; replace it in place (keeps depth).
                    let title = self
                        .entries
                        .last()
                        .map_or_else(|| "yaml".to_owned(), |e| e.title.clone());
                    self.shell.pop();
                    let v = self.detail_view(&title, &text);
                    self.shell.push(Box::new(v));
                    if let Some(e) = self.entries.last_mut() {
                        e.text = Some(text);
                    }
                }
                UiCmd::ResetAll => self.fresh = true,
                UiCmd::Header(h) => {
                    if let Some(t) = &mut self.title {
                        t.set(&h.context, &h.namespace);
                    }
                    self.shell.header.info = h;
                }
                UiCmd::Rbac(r) => self.shell.header.info.rbac = r,
                UiCmd::Completions(w) => self.shell.prompt_mut().set_completions(w),
            }
        }
    }

    fn sync_depth(&mut self) {
        let depth = self.shell.depth();
        if !self.fresh && depth < self.entries.len() {
            self.entries.truncate(depth);
            let _ = self.ctl.send(CtlMsg::Depth(depth));
        }
    }

    /// Copy `text` and say so on the status line.
    fn copy(&mut self, what: &str, text: &str) -> Vec<Action> {
        let Some(cb) = &mut self.clipboard else {
            return vec![Action::Error("no clipboard available".into())];
        };
        vec![match cb.copy(text) {
            Ok(Method::System) => Action::Status(format!("copied {what}")),
            Ok(Method::Osc52) => Action::Status(format!("copied {what} (via terminal)")),
            Err(e) => Action::Error(format!("copy failed: {e}")),
        }]
    }

    /// Route shell follow-ups: drill/commands go to the controller.
    fn process(&mut self, out: Vec<Action>) -> Vec<Action> {
        let intent = self.intent.take().unwrap_or(Intent::Drill);
        let mut keep = Vec::new();
        for a in out {
            match a {
                Action::Command(c) => match parse_drill(&c) {
                    Some(key) if intent == Intent::Copy => {
                        let name = row_name(key).to_owned();
                        keep.extend(self.copy(&format!("{name:?}"), &name));
                    }
                    Some(key) => {
                        let _ = self.ctl.send(CtlMsg::Select {
                            key: key.to_owned(),
                            intent,
                        });
                    }
                    None => {
                        let _ = self.ctl.send(CtlMsg::Command(c));
                    }
                },
                other => keep.push(other),
            }
        }
        keep
    }

    fn on_key(&mut self, k: Key) -> Vec<Action> {
        let plain = !k.ctrl && !k.alt;
        if self.shell.prompt().is_active() || !plain {
            let out = self.shell.handle_action(&Action::Key(k));
            return self.process(out);
        }
        let top = self.entries.last().map_or(Kind::Table, |e| e.kind);
        let forward = |me: &mut Self, key: Key, intent: Option<Intent>| {
            me.intent = intent;
            let out = me.shell.handle_action(&Action::Key(key));
            me.process(out)
        };
        let enter = || Key::new(KeyCode::Enter);
        match (top, k.code) {
            (Kind::Table, KeyCode::Char('y')) => forward(self, enter(), Some(Intent::Yaml)),
            (Kind::Table, KeyCode::Char('d')) => forward(self, enter(), Some(Intent::Describe)),
            (Kind::Table, KeyCode::Char('l')) => forward(self, enter(), Some(Intent::Logs)),
            (Kind::Table, KeyCode::Char('p')) => forward(self, enter(), Some(Intent::PreviousLogs)),
            (Kind::Table, KeyCode::Char('x')) => forward(self, enter(), Some(Intent::Decode)),
            (Kind::Table, KeyCode::Char('c')) => forward(self, enter(), Some(Intent::Copy)),
            (_, KeyCode::Char('q')) => {
                if self.shell.depth() <= 1 {
                    vec![Action::Quit]
                } else {
                    forward(self, Key::new(KeyCode::Esc), None)
                }
            }
            (Kind::Detail, KeyCode::Char('m')) => {
                let _ = self.ctl.send(CtlMsg::ToggleManaged);
                Vec::new()
            }
            (Kind::Detail, KeyCode::Char('x')) => {
                let _ = self.ctl.send(CtlMsg::ToggleDecode);
                Vec::new()
            }
            (Kind::Detail, KeyCode::Char('c')) => {
                let text = self.entries.last().and_then(|e| e.text.clone());
                match text {
                    Some(t) => self.copy("view", &t),
                    None => Vec::new(),
                }
            }
            (Kind::Log, KeyCode::Char(c)) if Window::from_key(c).is_some() => {
                if let Some(w) = Window::from_key(c) {
                    let _ = self.ctl.send(CtlMsg::LogWindow(w));
                }
                vec![Action::Render]
            }
            _ => forward(self, k, None),
        }
    }
}

impl Component for Root {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.drain_ui();
        let out = match action {
            Action::Key(k) => self.on_key(*k),
            Action::Paste(t) => self.shell.handle_paste(t),
            other => {
                let out = self.shell.handle_action(other);
                self.process(out)
            }
        };
        self.sync_depth();
        out
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.drain_ui();
        self.shell.draw(frame, area);
    }

    fn handle_paste(&mut self, text: &str) -> Vec<Action> {
        self.shell.handle_paste(text)
    }

    fn handle_mouse(&mut self, event: &k9rs_tui::input::MouseInput) -> Vec<Action> {
        self.shell.handle_mouse(event)
    }

    fn title(&self) -> String {
        self.shell.title()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{CellValue, ColumnSpec, Delta, Gvr, Health, ObjectKey, Row};
    use tokio::sync::mpsc::unbounded_channel;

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
            labels: BTreeMap::new(),
        };
        root.handle_action(&Action::TableDelta(gvr, Delta::Reset(vec![row])));
        (root, ctl_rx)
    }

    use std::collections::BTreeMap;

    #[test]
    fn enter_y_d_become_select_messages() {
        let (mut root, mut rx) = root_with_table();
        assert_eq!(root.depth(), 1);
        root.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        root.handle_action(&key('y'));
        root.handle_action(&key('d'));
        let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let sel = |intent| CtlMsg::Select {
            key: "ns/web".into(),
            intent,
        };
        assert_eq!(
            got,
            [sel(Intent::Drill), sel(Intent::Yaml), sel(Intent::Describe)]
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
        assert_eq!(rx.try_recv().unwrap(), CtlMsg::Command("ctx".into()));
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
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn row_keys_map_to_intents() {
        let (mut root, mut rx) = root_with_table();
        for c in ['l', 'p', 'x'] {
            root.handle_action(&key(c));
        }
        let sel = |intent| CtlMsg::Select {
            key: "ns/web".into(),
            intent,
        };
        assert_eq!(
            ctl_msgs(&mut rx),
            [
                sel(Intent::Logs),
                sel(Intent::PreviousLogs),
                sel(Intent::Decode)
            ]
        );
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
        assert!(ctl_msgs(&mut rx).is_empty());
    }

    #[test]
    fn c_in_a_detail_view_copies_its_text() {
        let (ctl_tx, mut rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let copies = Copies::default();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false)
            .with_clipboard(Box::new(copies.clone()));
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
        ui_tx.send(UiCmd::SetDetailText("a: 1\n".into())).unwrap();
        root.handle_action(&Action::Render);
        assert_eq!(root.title(), "yaml ns/web");
        root.handle_action(&key('c'));
        assert_eq!(copies.0.lock().unwrap().last().unwrap(), "a: 1\n");
    }

    #[test]
    fn digits_in_a_log_view_choose_the_time_window() {
        use crate::logs::{SharedLog, Window};
        use k9rs_tui::{LogView, LogViewConfig};
        let (ctl_tx, mut rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
        let log = SharedLog::new(LogView::new(LogViewConfig::default()));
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
        assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Depth(1)]);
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
    fn yaml_detail_views_are_syntax_highlighted() {
        use ratatui::style::Color;
        let (ctl_tx, _rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
        ui_tx
            .send(UiCmd::PushDetail {
                title: "yaml".into(),
                text: "name: web\nreplicas: 3\n".into(),
            })
            .unwrap();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 10)).unwrap();
        term.draw(|f| root.draw(f, f.area())).unwrap();
        let buf = term.backend().buffer();
        // Body starts below header (2) + crumbs (1) + frame edge (1).
        let colours: std::collections::HashSet<Color> = (1..12).map(|x| buf[(x, 4)].fg).collect();
        assert!(
            colours.len() > 1,
            "key and value share a colour: {colours:?}"
        );
    }

    #[test]
    fn row_names_drop_the_namespace_only() {
        assert_eq!(row_name("ns/web"), "web");
        assert_eq!(row_name("node-1"), "node-1");
        assert_eq!(row_name("/"), "/");
    }
}
