//! A stack of views; Esc pops.

use k9rs_core::Action;
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::component::{Component, KeyHint, Selection};
use crate::input::MouseInput;

/// Holds boxed components; only the top one is drawn and receives input.
/// Data actions ([`Action::TableDelta`], [`Action::SetColumns`],
/// [`Action::ConnState`], `Tick`, `Resize`) go to **every** view so views below
/// stay current while hidden.
#[derive(Default)]
pub struct ViewStack {
    views: Vec<Box<dyn Component>>,
}

impl ViewStack {
    /// An empty stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a view; it becomes the active one.
    pub fn push(&mut self, view: Box<dyn Component>) {
        self.views.push(view);
    }

    /// Pop the top view. The last view is never popped (returns `None`).
    pub fn pop(&mut self) -> Option<Box<dyn Component>> {
        if self.views.len() > 1 {
            self.views.pop()
        } else {
            None
        }
    }

    /// Replace the text of the top view; `false` when it holds none.
    pub fn replace_top_text(&mut self, text: &str) -> bool {
        self.views.last_mut().is_some_and(|v| v.replace_text(text))
    }

    /// Number of views.
    pub fn len(&self) -> usize {
        self.views.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.views.is_empty()
    }

    /// Titles bottom to top (breadcrumbs).
    pub fn titles(&self) -> Vec<String> {
        self.views.iter().map(|v| v.title()).collect()
    }

    /// Hints of the top view.
    pub fn hints(&self) -> Vec<KeyHint> {
        self.views.last().map_or_else(Vec::new, |v| v.hints())
    }

    /// Data every view needs, not just the one with the keys.
    pub(crate) fn is_broadcast(action: &Action) -> bool {
        matches!(
            action,
            Action::TableDelta(..)
                | Action::SetColumns(..)
                | Action::ConnState(_)
                | Action::ViewConn(..)
                | Action::Tick
                | Action::Resize(..)
        )
    }
}

impl Component for ViewStack {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        if Self::is_broadcast(action) {
            let top = self.views.len().saturating_sub(1);
            let mut out = Vec::new();
            for (i, v) in self.views.iter_mut().enumerate() {
                let mut replies = v.handle_action(action);
                // Hidden views do not ask for a redraw.
                if i < top {
                    replies.retain(|r| *r != Action::Render);
                }
                out.extend(replies);
            }
            out
        } else {
            self.views
                .last_mut()
                .map_or_else(Vec::new, |v| v.handle_action(action))
        }
    }

    fn refresh(&mut self) {
        if let Some(v) = self.views.last_mut() {
            v.refresh();
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        if let Some(v) = self.views.last_mut() {
            v.draw(frame, area);
        }
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        self.views
            .last_mut()
            .map_or_else(Vec::new, |v| v.handle_mouse(event))
    }

    fn title(&self) -> String {
        self.views.last().map_or_else(String::new, |v| v.title())
    }

    fn frame_title(&self, theme: &crate::theme::Theme) -> Option<ratatui::text::Line<'static>> {
        self.views.last().and_then(|v| v.frame_title(theme))
    }

    fn conn_state(&self) -> Option<k9rs_core::ConnState> {
        self.views.last().and_then(|v| v.conn_state())
    }

    fn column_choices(&self) -> Option<Vec<(String, bool)>> {
        self.views.last().and_then(|v| v.column_choices())
    }

    fn set_column_layout(&mut self, layout: Option<k9rs_config::state::ColumnLayout>) {
        if let Some(v) = self.views.last_mut() {
            v.set_column_layout(layout);
        }
    }

    fn resort(&mut self, view: &k9rs_core::Gvr, column: &str, descending: bool) {
        let each = self.views.iter_mut();
        each.for_each(|v| v.resort(view, column, descending));
    }

    fn set_keymap(&mut self, table: &std::sync::Arc<crate::Keymap>) {
        self.views.iter_mut().for_each(|v| v.set_keymap(table));
    }

    fn set_mouse(&mut self, on: bool) {
        self.views.iter_mut().for_each(|v| v.set_mouse(on));
    }

    fn owns_escape(&self) -> bool {
        self.views.last().is_some_and(|v| v.owns_escape())
    }

    fn selection(&self) -> Option<Selection> {
        self.views.last().and_then(|v| v.selection())
    }

    fn filter_text(&self) -> Option<String> {
        self.views.last().and_then(|v| v.filter_text())
    }

    fn export_csv(&self) -> Option<String> {
        self.views.last().and_then(|v| v.export_csv())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Probe(&'static str, Rc<RefCell<Vec<String>>>);
    impl Component for Probe {
        fn handle_action(&mut self, a: &Action) -> Vec<Action> {
            self.1.borrow_mut().push(format!("{}:{a:?}", self.0));
            Vec::new()
        }
        fn draw(&mut self, _: &mut Frame, _: Rect) {}
        fn title(&self) -> String {
            self.0.to_owned()
        }
    }

    #[test]
    fn push_pop_and_routing() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut s = ViewStack::new();
        s.push(Box::new(Probe("a", log.clone())));
        s.push(Box::new(Probe("b", log.clone())));
        assert_eq!(s.titles(), ["a", "b"]);
        s.handle_action(&Action::SetFilter("x".into()));
        s.handle_action(&Action::Tick);
        let l = log.borrow().clone();
        assert_eq!(l.len(), 3); // filter -> top only; tick -> both
        assert!(l[0].starts_with("b:"));
        assert!(s.pop().is_some());
        assert!(s.pop().is_none(), "root view stays");
        assert_eq!(s.len(), 1);
    }
}
