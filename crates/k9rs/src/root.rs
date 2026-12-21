//! [`Root`]: the TUI root component. Wraps the tui [`Shell`], applies
//! controller UI commands, shows modal dialogs and turns row-level keys into
//! controller messages.
//!
//! The table emits [`Action::Select`] on Enter and passes every key it does not
//! bind up as [`Action::Key`]; `y`/`d` become [`CtlMsg::Select`] with an intent
//! and everything else (delete, scale, plugins, ...) becomes [`CtlMsg::Key`]
//! carrying the table's [`Selection`], so the controller can look it up in the
//! action table. While a dialog is open it owns every key and paste.

use std::collections::VecDeque;
use std::sync::Arc;

use k9rs_core::{Action, Gvr, Key, KeyCode, MouseAction};
use k9rs_tui::input::MouseInput;
use k9rs_tui::{
    Component, DetailView, Dialog, DialogEvent, KeyHint, Keymap, Shell, TableView, Theme,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::actions;
use crate::msg::{CtlMsg, Intent, UiCmd};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Table,
    Detail,
}

/// Per-view bookkeeping parallel to the shell's view stack.
struct ViewMeta {
    kind: Kind,
    /// The unique view GVR of a table (hints are addressed by it).
    gvr: Option<Gvr>,
    hints: Vec<KeyHint>,
}

/// See the module docs.
pub struct Root {
    shell: Shell,
    views: Vec<ViewMeta>,
    fresh: bool,
    ctl: UnboundedSender<CtlMsg>,
    ui_rx: UnboundedReceiver<UiCmd>,
    table_map: Arc<Keymap>,
    detail_map: Arc<Keymap>,
    theme: Theme,
    mouse: bool,
    /// Open dialogs; the front one is shown and owns the keyboard.
    modals: VecDeque<(u64, Box<dyn Dialog>)>,
}

impl Root {
    /// A root showing a "connecting" placeholder until the controller pushes views.
    pub fn new(
        ctl: UnboundedSender<CtlMsg>,
        ui_rx: UnboundedReceiver<UiCmd>,
        theme: Theme,
        mouse: bool,
    ) -> Self {
        let table_map = Arc::new(actions::table_keymap());
        let detail_map = Arc::new(Keymap::detail());
        let mut shell = Shell::new(table_map.clone(), theme.clone());
        shell.push(Box::new(DetailView::new(
            "k9rs",
            "Connecting…\n\nq quits",
            detail_map.clone(),
        )));
        Self {
            shell,
            views: vec![ViewMeta {
                kind: Kind::Detail,
                gvr: None,
                hints: Vec::new(),
            }],
            // The first real view replaces the placeholder, so the root's depth
            // matches the controller's view list.
            fresh: true,
            ctl,
            ui_rx,
            table_map,
            detail_map,
            theme,
            mouse,
            modals: VecDeque::new(),
        }
    }

    /// Titles of the views (tests).
    pub fn depth(&self) -> usize {
        self.shell.depth()
    }

    /// Is a dialog open?
    pub fn has_dialog(&self) -> bool {
        !self.modals.is_empty()
    }

    fn push(&mut self, kind: Kind, gvr: Option<Gvr>, view: Box<dyn Component>) {
        if self.fresh {
            self.shell.reset_views();
            self.views.clear();
            self.fresh = false;
        }
        self.shell.push(view);
        self.views.push(ViewMeta {
            kind,
            gvr,
            hints: Vec::new(),
        });
        self.sync_hints();
    }

    fn sync_hints(&mut self) {
        let hints = self.views.last().map(|v| v.hints.clone());
        self.shell.set_extra_hints(hints.unwrap_or_default());
    }

    fn drain_ui(&mut self) {
        while let Ok(cmd) = self.ui_rx.try_recv() {
            match cmd {
                UiCmd::PushTable { gvr, title } => {
                    let v = TableView::new(gvr.clone(), self.table_map.clone())
                        .with_theme(self.theme.clone())
                        .with_mouse(self.mouse);
                    let _ = &title; // TODO(phase-1): TableView titles are fixed to the resource name.
                    self.push(Kind::Table, Some(gvr), Box::new(v));
                }
                UiCmd::PushDetail { title, text } => {
                    let v = DetailView::new(title, &text, self.detail_map.clone())
                        .with_theme(self.theme.clone());
                    self.push(Kind::Detail, None, Box::new(v));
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
                UiCmd::Dialog { token, mut dialog } => {
                    dialog.set_theme(&self.theme);
                    self.modals.push_back((token, dialog));
                }
                UiCmd::Hints { view, hints } => {
                    if let Some(m) = self
                        .views
                        .iter_mut()
                        .find(|m| m.gvr.as_ref() == Some(&view))
                    {
                        m.hints = hints;
                    }
                    self.sync_hints();
                }
            }
        }
    }

    fn sync_depth(&mut self) {
        let depth = self.shell.depth();
        if !self.fresh && depth < self.views.len() {
            self.views.truncate(depth);
            self.sync_hints();
            let _ = self.ctl.send(CtlMsg::Depth(depth));
        }
    }

    /// Route shell follow-ups: selections, commands and unbound keys go to the controller.
    fn process(&mut self, out: Vec<Action>) -> Vec<Action> {
        let mut keep = Vec::new();
        for a in out {
            match a {
                Action::Command(c) => {
                    let _ = self.ctl.send(CtlMsg::Command(c));
                }
                Action::Select(key) => {
                    let _ = self.ctl.send(CtlMsg::Select {
                        key: key.to_string(),
                        intent: Intent::Drill,
                    });
                }
                Action::Key(k) => keep.extend(self.unhandled_key(k)),
                other => keep.push(other),
            }
        }
        keep
    }

    /// A key the top view did not bind.
    fn unhandled_key(&mut self, k: Key) -> Vec<Action> {
        if self.views.last().map(|v| v.kind) != Some(Kind::Table) {
            return Vec::new();
        }
        let selection = self.shell.selection().unwrap_or_default();
        let plain = !k.ctrl && !k.alt;
        let intent = match k.code {
            KeyCode::Char('y') if plain => Some(Intent::Yaml),
            KeyCode::Char('d') if plain => Some(Intent::Describe),
            _ => None,
        };
        let msg = match (intent, &selection.key) {
            (Some(intent), Some(key)) => CtlMsg::Select {
                key: key.to_string(),
                intent,
            },
            (Some(_), None) => return Vec::new(),
            (None, _) => CtlMsg::Key { key: k, selection },
        };
        let _ = self.ctl.send(msg);
        Vec::new()
    }

    fn dialog_key(&mut self, k: Key) -> Vec<Action> {
        let Some((token, dialog)) = self.modals.front_mut() else {
            return Vec::new();
        };
        let token = *token;
        let value = match dialog.handle_key(&k) {
            DialogEvent::Pending => return vec![Action::Render],
            DialogEvent::Cancel => None,
            DialogEvent::Submit(v) => Some(v),
        };
        self.modals.pop_front();
        let _ = self.ctl.send(CtlMsg::Dialog { token, value });
        vec![Action::Render]
    }

    fn on_key(&mut self, k: Key) -> Vec<Action> {
        if self.has_dialog() {
            return self.dialog_key(k);
        }
        let plain = !k.ctrl && !k.alt;
        if self.shell.prompt().is_active() || !plain {
            let out = self.shell.handle_action(&Action::Key(k));
            return self.process(out);
        }
        let top = self.views.last().map_or(Kind::Table, |v| v.kind);
        match (top, k.code) {
            (_, KeyCode::Char('q')) => {
                if self.shell.depth() <= 1 {
                    vec![Action::Quit]
                } else {
                    let out = self
                        .shell
                        .handle_action(&Action::Key(Key::new(KeyCode::Esc)));
                    self.process(out)
                }
            }
            (Kind::Detail, KeyCode::Char('m')) => {
                let _ = self.ctl.send(CtlMsg::ToggleManaged);
                Vec::new()
            }
            _ => {
                let out = self.shell.handle_action(&Action::Key(k));
                self.process(out)
            }
        }
    }
}

impl Component for Root {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.drain_ui();
        let out = match action {
            Action::Key(k) => self.on_key(*k),
            Action::Paste(t) => self.handle_paste(t),
            Action::Mouse(m) => {
                let ev = match *m {
                    MouseAction::Click { col, row } => MouseInput::Click { col, row },
                    MouseAction::ScrollUp => MouseInput::ScrollUp,
                    MouseAction::ScrollDown => MouseInput::ScrollDown,
                };
                self.handle_mouse(&ev)
            }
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
        if let Some((_, dialog)) = self.modals.front_mut() {
            dialog.draw(frame, area);
        }
    }

    fn handle_paste(&mut self, text: &str) -> Vec<Action> {
        if let Some((_, dialog)) = self.modals.front_mut() {
            dialog.handle_paste(text);
            return vec![Action::Render];
        }
        self.shell.handle_paste(text)
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        if self.has_dialog() {
            return Vec::new();
        }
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
