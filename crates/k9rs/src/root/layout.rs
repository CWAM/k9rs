//! Tabs and panes: their keys and keeping the views in step with them.

use k9rs_core::Action;
use k9rs_tui::keymap::normalize;
use k9rs_tui::layout::Layout;
use k9rs_tui::{LayoutOp, PaneId, Split};

use super::Root;
use super::views::PaneViews;
use crate::actions;
use crate::keys::Press;
use crate::msg::CtlMsg;

/// Default key, action id and effect of the tab and pane keys.
const LAYOUT_KEYS: [(&str, &str, LayoutOp); 8] = [
    ("alt-t", "tab.new", LayoutOp::NewTab),
    ("alt-w", "tab.close", LayoutOp::CloseTab),
    ("}", "tab.next", LayoutOp::NextTab),
    ("{", "tab.prev", LayoutOp::PrevTab),
    (
        "alt-v",
        "pane.split_vertical",
        LayoutOp::Split(Split::SideBySide),
    ),
    (
        "alt-h",
        "pane.split_horizontal",
        LayoutOp::Split(Split::Stacked),
    ),
    ("alt-o", "pane.focus_next", LayoutOp::FocusNext),
    ("alt-q", "pane.close", LayoutOp::ClosePane),
];

impl Root {
    /// Bring the views in step with the shell's tabs and panes.
    pub(super) fn set_layout(&mut self, layout: Layout) {
        for id in self.shell.set_layout(layout) {
            let view = self.placeholder_view();
            self.shell.push_in(id, view);
        }
        self.sync_panes();
    }

    fn sync_panes(&mut self) {
        let layout = self.shell.layout();
        self.panes.retain(|id, _| layout.contains(*id));
        for id in layout.panes() {
            self.panes.entry(id).or_insert_with(PaneViews::placeholder);
        }
    }

    /// Change the tabs and panes and tell the controller; `then` is the
    /// command for a new pane.
    pub(super) fn layout_op(&mut self, op: LayoutOp, then: Option<String>) -> Vec<Action> {
        let mut layout = self.shell.layout().clone();
        if !layout.apply(op) {
            let why = match op {
                LayoutOp::GoTab(n) if n > layout.tabs().len() => format!("no tab {n}"),
                LayoutOp::Split(_) => "no room for another pane".to_owned(),
                LayoutOp::CloseTab | LayoutOp::ClosePane => return vec![Action::Quit],
                _ => return Vec::new(),
            };
            return vec![Action::Status(why)];
        }
        self.snapshot();
        let new = layout.panes().find(|p| !self.panes.contains_key(p));
        self.set_layout(layout);
        self.layout_changed(new.map(|id| (id, then)));
        vec![Action::Render]
    }

    /// The focus or the panes changed.
    pub(super) fn layout_changed(&mut self, open: Option<(PaneId, Option<String>)>) {
        self.sync_panes();
        self.sync_hints();
        let _ = self.ctl.send(CtlMsg::Layout {
            layout: self.shell.layout().clone(),
            open,
        });
    }

    /// The keys that work on tabs and panes, from every view.
    pub(super) fn layout_key(&mut self, press: &Press) -> Option<Vec<Action>> {
        let k = normalize(press.key);
        let is = |spec: &str, id: &str| press.allows(id) && actions::single_key(spec) == Some(k);
        if let Some((_, _, op)) = LAYOUT_KEYS.iter().find(|(spec, id, _)| is(spec, id)) {
            return Some(self.layout_op(*op, None));
        }
        // With no tab `n` the key is left to the view (and to plugins).
        let tabs = self.shell.layout().tabs().len();
        let n = (1..=tabs.min(9)).find(|n| is(&format!("f{n}"), &format!("tab.go_{n}")))?;
        (tabs > 1).then(|| self.layout_op(LayoutOp::GoTab(n), None))
    }
}
