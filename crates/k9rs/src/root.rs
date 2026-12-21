//! [`Root`]: the TUI root component. Wraps the tui [`Shell`], applies
//! controller UI commands, and turns row-level keys into controller messages.
//!
//! The tui's table does not expose its cursor, so `y`/`d` are implemented by
//! forwarding `Enter` to the shell and rewriting the `drill …` command the
//! table answers with into a [`CtlMsg::Select`] carrying the intent.

use std::sync::Arc;

use k9rs_core::{Action, Key, KeyCode};
use k9rs_tui::table_view::parse_drill;
use k9rs_tui::{Component, DetailView, Keymap, Shell, TableView, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::msg::{CtlMsg, Intent, UiCmd};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Table,
    Detail,
}

/// See the module docs.
pub struct Root {
    shell: Shell,
    kinds: Vec<Kind>,
    fresh: bool,
    ctl: UnboundedSender<CtlMsg>,
    ui_rx: UnboundedReceiver<UiCmd>,
    table_map: Arc<Keymap>,
    detail_map: Arc<Keymap>,
    theme: Theme,
    mouse: bool,
    intent: Option<Intent>,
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
        shell.push(Box::new(DetailView::new(
            "k9rs",
            "Connecting…\n\nq quits",
            detail_map.clone(),
        )));
        Self {
            shell,
            kinds: vec![Kind::Detail],
            fresh: false,
            ctl,
            ui_rx,
            table_map,
            detail_map,
            theme,
            mouse,
            intent: None,
        }
    }

    /// Titles of the views (tests).
    pub fn depth(&self) -> usize {
        self.shell.depth()
    }

    fn push(&mut self, kind: Kind, view: Box<dyn Component>) {
        if self.fresh {
            self.shell = Shell::new(self.table_map.clone(), self.theme.clone());
            self.kinds.clear();
            self.fresh = false;
        }
        self.shell.push(view);
        self.kinds.push(kind);
    }

    fn drain_ui(&mut self) {
        while let Ok(cmd) = self.ui_rx.try_recv() {
            match cmd {
                UiCmd::PushTable { gvr, title } => {
                    let mut v = TableView::new(gvr, self.table_map.clone())
                        .with_theme(self.theme.clone())
                        .with_mouse(self.mouse);
                    let _ = &title; // TODO(phase-1): TableView titles are fixed to the resource name.
                    v = v.with_mouse(self.mouse);
                    self.push(Kind::Table, Box::new(v));
                }
                UiCmd::PushDetail { title, text } => {
                    let v = DetailView::new(title, &text, self.detail_map.clone())
                        .with_theme(self.theme.clone());
                    self.push(Kind::Detail, Box::new(v));
                }
                UiCmd::SetDetailText(text) => {
                    // The shell owns the view; replace it in place (keeps depth).
                    self.shell.pop();
                    let v = DetailView::new("yaml", &text, self.detail_map.clone())
                        .with_theme(self.theme.clone());
                    self.shell.push(Box::new(v));
                }
                UiCmd::ResetAll => self.fresh = true,
                UiCmd::Header(h) => self.shell.header.info = h,
                UiCmd::Rbac(r) => self.shell.header.info.rbac = r,
                UiCmd::Completions(w) => self.shell.prompt_mut().set_completions(w),
            }
        }
    }

    fn sync_depth(&mut self) {
        let depth = self.shell.depth();
        if !self.fresh && depth < self.kinds.len() {
            self.kinds.truncate(depth);
            let _ = self.ctl.send(CtlMsg::Depth(depth));
        }
    }

    /// Route shell follow-ups: drill/commands go to the controller.
    fn process(&mut self, out: Vec<Action>) -> Vec<Action> {
        let intent = self.intent.take().unwrap_or(Intent::Drill);
        let mut keep = Vec::new();
        for a in out {
            match a {
                Action::Command(c) => {
                    let msg = match parse_drill(&c) {
                        Some(key) => CtlMsg::Select {
                            key: key.to_owned(),
                            intent,
                        },
                        None => CtlMsg::Command(c),
                    };
                    let _ = self.ctl.send(msg);
                }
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
        let top = self.kinds.last().copied().unwrap_or(Kind::Table);
        let forward = |me: &mut Self, key: Key, intent: Option<Intent>| {
            me.intent = intent;
            let out = me.shell.handle_action(&Action::Key(key));
            me.process(out)
        };
        match (top, k.code) {
            (Kind::Table, KeyCode::Char('y')) => {
                forward(self, Key::new(KeyCode::Enter), Some(Intent::Yaml))
            }
            (Kind::Table, KeyCode::Char('d')) => {
                forward(self, Key::new(KeyCode::Enter), Some(Intent::Describe))
            }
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
}
