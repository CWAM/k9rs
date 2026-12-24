//! The [`Component`] trait.

use k9rs_core::{Action, ObjectKey};
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::input::MouseInput;

/// A footer key hint: the key as typed and what it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHint {
    /// e.g. `"<ctrl-d>"`.
    pub key: String,
    /// e.g. `"half page down"`.
    pub desc: String,
    /// The key is bound but refused here (RBAC): drawn greyed out.
    pub denied: bool,
}

impl KeyHint {
    /// Build a hint; `key` is wrapped in `<>`.
    pub fn new(key: impl std::fmt::Display, desc: impl Into<String>) -> Self {
        Self {
            key: format!("<{key}>"),
            desc: desc.into(),
            denied: false,
        }
    }

    /// Mark the hint as refused to this user.
    #[must_use]
    pub fn denied(mut self) -> Self {
        self.denied = true;
        self
    }
}

/// What a view has selected: the cursor row, marked rows and the row's cells.
/// Returned by [`Component::selection`] so the application can run actions on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// The row under the cursor.
    pub key: Option<ObjectKey>,
    /// Marked rows that are visible, in display order.
    pub marked: Vec<ObjectKey>,
    /// `(column name, displayed text)` of the cursor row, every column.
    pub columns: Vec<(String, String)>,
    /// The active filter text.
    pub filter: String,
}

/// A piece of UI with its own state.
pub trait Component {
    /// React to an action. Return follow-up actions (they are queued, not run
    /// recursively). The app redraws after any action other than `Tick`; return
    /// `Action::Render` from `Tick` handling to request a redraw.
    fn handle_action(&mut self, action: &Action) -> Vec<Action>;

    /// Draw into `area` of `frame`.
    fn draw(&mut self, frame: &mut Frame, area: Rect);

    /// Bracketed-paste text. Only components with a text input should override
    /// this: pasted text must never reach action keys (k9s #4292), so the
    /// default drops it.
    fn handle_paste(&mut self, _text: &str) -> Vec<Action> {
        Vec::new()
    }

    /// Show `text` instead, keeping the scroll position. `false` (the default)
    /// for views that do not show a text.
    fn replace_text(&mut self, _text: &str) -> bool {
        false
    }

    /// Mouse input (only delivered when mouse support is enabled).
    fn handle_mouse(&mut self, _event: &MouseInput) -> Vec<Action> {
        Vec::new()
    }

    /// Short title for the breadcrumb trail.
    fn title(&self) -> String {
        String::new()
    }

    /// Footer key hints for this component.
    fn hints(&self) -> Vec<KeyHint> {
        Vec::new()
    }

    /// `true` while Esc closes something inside the view (an overlay), so the
    /// shell must not treat it as "back".
    fn owns_escape(&self) -> bool {
        false
    }

    /// The filter a view without a [`selection`](Self::selection) has now, if
    /// it keeps track: it may drop the filter by itself.
    fn filter_text(&self) -> Option<String> {
        None
    }

    /// The selection of a table-like view; `None` for views without rows.
    fn selection(&self) -> Option<Selection> {
        None
    }

    /// The rows on screen as CSV, for views that are tables.
    fn export_csv(&self) -> Option<String> {
        None
    }
}
