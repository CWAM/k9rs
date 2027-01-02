//! [`Root`]: the TUI root component. Wraps the tui [`Shell`], applies
//! controller UI commands, shows modal dialogs and turns row-level keys into
//! controller messages.
//!
//! The table emits [`Action::Select`] on Enter and passes every key it does not
//! bind up as [`Action::Key`]. `y`/`d`/`l`/`p`/`x` become [`CtlMsg::Select`]
//! with an intent for the selected row; `c` copies the selected name (it needs
//! the clipboard, not the cluster; on nodes `c` is *cordon* instead); everything
//! else (delete, scale, plugins, ...) becomes [`CtlMsg::Key`] carrying the
//! table's [`Selection`], so the controller can look it up in the action table.
//! Keys of `override: true` plugins ([`UiCmd::Overrides`]) skip the built-in
//! meaning and go to the controller too.
//!
//! `c` mirrors k9s: it copies everywhere except on the nodes table, where it is
//! *cordon*. In `--readonly` mode k9s does not bind cordon, so there `c` copies
//! on nodes as well.
//!
//! While a dialog is open it owns every key and paste. While an action is being
//! prepared ([`UiCmd::Busy`]) keys are dropped; Esc cancels the action.
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use k9rs_config::Env;
use k9rs_core::{Action, Key, MouseAction};
#[cfg(doc)]
use k9rs_tui::Selection;
use k9rs_tui::chrome::ChromeOptions;
use k9rs_tui::input::MouseInput;
use k9rs_tui::{Component, Dialog, Keymap, PaneId, Shell, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Span;
use ratatui::widgets::{Clear, Paragraph};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use self::ui_cmd::Prepared;
use self::views::{Kind, PaneViews};
use crate::clipboard::Clipboard;
use crate::hotkeys::Hotkeys;
use crate::keys::{Keys, Press};
use crate::msg::{CtlMsg, Intent, UiCmd};
use crate::multi;
use crate::prefs::Prefs;
use crate::terminal_title::TerminalTitle;

mod dialogs;
mod dispatch;
mod export;
mod layout;
mod rows;
mod setup;
#[cfg(test)]
mod tests;
mod ui_cmd;
mod views;

/// See the module docs.
pub struct Root {
    shell: Shell,
    /// Parallel to the view stacks of the shell.
    panes: HashMap<PaneId, PaneViews>,
    /// The pane the controller's view commands are about.
    target: PaneId,
    ctl: UnboundedSender<CtlMsg>,
    ui_rx: UnboundedReceiver<UiCmd>,
    table_map: Arc<Keymap>,
    detail_map: Arc<Keymap>,
    logs_map: Arc<Keymap>,
    keys: Arc<Keys>,
    /// Follow-ups of controller commands, for the next action.
    later: Vec<Action>,
    /// The press being handled, for the keys the views pass back.
    press: Option<Press>,
    /// The environment `ctrl-s` finds the screen dump directory in.
    screen_dumps: Option<Env>,
    theme: Theme,
    chrome: ChromeOptions,
    mouse: bool,
    title: Option<TerminalTitle>,
    clipboard: Option<Box<dyn Clipboard>>,
    /// Open dialogs; the front one is shown and owns the keyboard.
    modals: VecDeque<(u64, Box<dyn Dialog>)>,
    /// An action is being prepared; keys are dropped.
    busy: bool,
    read_only: bool,
    prepared: Prepared,
    /// Initial sort of the next table (column, newest first).
    sort: Option<(String, bool)>,
    sort_probe: Option<k9rs_tui::SortProbe>,
    /// A key the command palette asked for.
    replay: Option<Key>,
    /// Tells the app a table's background job has finished.
    wake: Option<Wake>,
    hotkeys: Arc<Hotkeys>,
    prefs: Prefs,
}

/// Called from a worker thread when a table has a new result to draw.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

impl Root {
    /// Send `msg` as being about the view on screen.
    fn send_on_view(&self, msg: CtlMsg) {
        let pane = self.focused_pane();
        let top = pane.and_then(|p| p.views.last()).and_then(|v| v.id);
        // A view the controller does not know (plugin output) over ones it
        // does: it matches none of them.
        let view = top.or_else(|| pane.and_then(PaneViews::identified).map(|_| 0));
        let _ = self.ctl.send(match view {
            Some(view) => CtlMsg::On {
                view,
                msg: Box::new(msg),
            },
            None => msg,
        });
    }

    /// Tell the controller where the cursor is before leaving the view.
    fn snapshot(&self) {
        if let Some(s) = self.shell.selection() {
            self.send_on_view(CtlMsg::Snapshot {
                filter: s.filter,
                selected: s.key,
            });
        }
    }

    /// Route shell follow-ups: selections, commands and unbound keys go to the controller.
    fn process(&mut self, out: Vec<Action>) -> Vec<Action> {
        let mut keep = Vec::new();
        for a in out {
            match a {
                Action::Command(c) => {
                    self.snapshot();
                    let _ = self.ctl.send(CtlMsg::Command(c));
                }
                Action::Select(key) if self.top().is_some_and(|v| v.kind == Kind::Tree) => {
                    self.send_on_view(CtlMsg::Node(key));
                }
                // A line of the why view that names another object.
                Action::Select(key) if self.top().is_some_and(|v| v.kind == Kind::Panel) => {
                    self.send_on_view(CtlMsg::Open(key));
                }
                Action::Select(key) => {
                    self.snapshot();
                    let marked: Vec<String> = self
                        .shell
                        .selection()
                        .map(|s| s.marked)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|k| k.name)
                        .collect();
                    let namespaces = self.top_gvr().is_some_and(|g| g.resource == "namespaces");
                    self.send_on_view(if namespaces && !marked.is_empty() {
                        CtlMsg::Namespaces(marked)
                    } else {
                        CtlMsg::Select {
                            key: multi::row_ref(self.top_gvr(), &key),
                            intent: Intent::Drill,
                        }
                    });
                }
                Action::Key(k) => keep.extend(self.unhandled_key(k)),
                other => keep.push(other),
            }
        }
        keep
    }
}

impl Component for Root {
    fn redraws(&self, action: &Action) -> bool {
        match action {
            // Only the top view of each pane on screen is drawn.
            Action::TableDelta(gvr, _) | Action::SetColumns(gvr, _) => {
                self.shell.layout().visible().iter().any(|id| {
                    let top = self.panes.get(id).and_then(|p| p.views.last());
                    top.is_some_and(|v| v.gvr.as_ref() == Some(gvr))
                })
            }
            _ => true,
        }
    }

    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.drain_ui();
        let mut later = std::mem::take(&mut self.later);
        if let Some(k) = self.replay.take() {
            let mut out = self.on_key(k);
            self.sync_depth();
            if *action == Action::Render {
                out.append(&mut later);
                return out;
            }
        }
        let mut out = match action {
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
        out.append(&mut later);
        out
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.drain_ui();
        self.shell.draw(frame, area);
        if let Some((_, dialog)) = self.modals.front_mut() {
            dialog.draw(frame, area);
        } else if self.busy && area.height >= 2 {
            // Over the status line, just above the footer.
            let line = Rect::new(area.x, area.bottom() - 2, area.width, 1);
            frame.render_widget(Clear, line);
            let hint = Span::styled("working… (esc cancels)", self.theme.flash_info);
            frame.render_widget(Paragraph::new(hint).style(self.theme.body), line);
        }
    }

    fn handle_paste(&mut self, text: &str) -> Vec<Action> {
        if let Some((_, dialog)) = self.modals.front_mut() {
            dialog.handle_paste(text);
            return vec![Action::Render];
        }
        if self.busy {
            return Vec::new();
        }
        self.shell.handle_paste(text)
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        if self.has_dialog() || self.busy {
            return Vec::new();
        }
        let (focused, tab) = (self.focused(), self.shell.layout().active());
        // Before the click can move the focus away from the view.
        if matches!(event, MouseInput::Click { .. }) {
            self.snapshot();
        }
        let out = self.shell.handle_mouse(event);
        if (focused, tab) != (self.focused(), self.shell.layout().active()) {
            // Before anything the click selected.
            self.layout_changed(None);
        }
        // A double click selects, like Enter.
        self.process(out)
    }

    fn title(&self) -> String {
        self.shell.title()
    }
}
