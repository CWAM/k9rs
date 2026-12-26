//! Terminal-agnostic TEA messages.
//!
//! `k9rs-tui` maps crossterm events to [`Action`]s; nothing in core knows about
//! crossterm. The application layer injects data actions ([`Action::TableDelta`],
//! [`Action::SetColumns`], [`Action::ConnState`]) built from kube events.

use crate::event::ConnState;
use crate::gvr::{Gvr, Scope};
use crate::object::ObjectKey;
use crate::table::{ColumnSpec, Delta};

/// A key code, independent of any terminal library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// A printable character.
    Char(char),
    /// Enter / Return.
    Enter,
    /// Escape.
    Esc,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Home.
    Home,
    /// End.
    End,
    /// Function key `F(n)`.
    F(u8),
}

/// A key press with modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    /// The key.
    pub code: KeyCode,
    /// Control held.
    pub ctrl: bool,
    /// Alt/Option held.
    pub alt: bool,
    /// Shift held (for non-character keys; characters carry case themselves).
    pub shift: bool,
}

impl Key {
    /// A plain key with no modifiers.
    pub const fn new(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    /// `Ctrl` + a character.
    pub const fn ctrl(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            ctrl: true,
            alt: false,
            shift: false,
        }
    }
}

/// A mouse event reduced to what the UI uses, independent of any terminal library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    /// Left click at (column, row).
    Click {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
    },
    /// Wheel up.
    ScrollUp,
    /// Wheel down.
    ScrollDown,
}

/// Everything that can change application state.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Leave the application.
    Quit,
    /// Periodic tick (about 1 Hz-10 Hz) for time-based columns and spinners.
    Tick,
    /// Request a redraw.
    Render,
    /// Terminal resized to `(columns, rows)`.
    Resize(u16, u16),
    /// A key press that no mapping consumed.
    Key(Key),
    /// Open a resource list.
    Navigate(Gvr, Scope),
    /// Set the active filter text.
    SetFilter(String),
    /// A `:command` entered in the command prompt.
    Command(String),
    /// Bracketed-paste text. Only a focused text input may consume it; it must
    /// never be interpreted as key presses.
    Paste(String),
    /// A mouse event (only produced when mouse support is on).
    Mouse(MouseAction),
    /// The user chose an object (Enter on a row): drill down into it.
    Select(ObjectKey),
    /// Show an error in the status bar / error pane.
    Error(String),
    /// Show an informational status message.
    Status(String),
    /// Columns for a resource became known or changed.
    SetColumns(Gvr, Vec<ColumnSpec>),
    /// Row changes for a resource.
    TableDelta(Gvr, Delta),
    /// The state of the session's connection changed.
    ConnState(ConnState),
    /// The state of the watch feeding the views of one resource changed. It
    /// says nothing about other views.
    ViewConn(Gvr, ConnState),
}
