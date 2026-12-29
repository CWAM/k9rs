//! The [`Component`] trait.

use crate::theme::Theme;
use k9rs_config::state::ColumnLayout;
use k9rs_core::{Action, ObjectKey};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;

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

    /// Can `action` change what is on screen? `false` saves the redraw for
    /// data that only reaches hidden views.
    fn redraws(&self, _action: &Action) -> bool {
        true
    }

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

    /// Take in what arrived since the last frame, before the title and the
    /// contents of the next one are read.
    fn refresh(&mut self) {}

    /// The title of the view's frame, in the theme's title styles; `None` to
    /// draw [`title`](Self::title) plainly.
    fn frame_title(&self, _theme: &Theme) -> Option<Line<'static>> {
        None
    }

    /// The state of the watch that feeds this view, when it has its own.
    fn conn_state(&self) -> Option<k9rs_core::ConnState> {
        None
    }

    /// The columns of a table as `(name, shown)`, in display order; `None`
    /// for views without columns to choose.
    fn column_choices(&self) -> Option<Vec<(String, bool)>> {
        None
    }

    /// Show these columns in this order (`None`: the default ones).
    fn set_column_layout(&mut self, _layout: Option<ColumnLayout>) {}

    /// Sort the table listening on `view` by the column called `column`.
    fn resort(&mut self, _view: &k9rs_core::Gvr, _column: &str, _descending: bool) {}

    /// Use new table bindings in a view already open.
    fn set_keymap(&mut self, _table: &std::sync::Arc<crate::Keymap>) {}

    /// Turn mouse handling on or off in a view already open.
    fn set_mouse(&mut self, _on: bool) {}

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
