//! Messages between the UI root and the controller.

use k9rs_core::Gvr;
use k9rs_tui::chrome::Rbac;

/// What the user wants done with the selected row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// Enter: drill down.
    Drill,
    /// `y`: show YAML.
    Yaml,
    /// `d`: describe.
    Describe,
    /// `l`: logs.
    Logs,
    /// `p`: logs of the previous container instance.
    PreviousLogs,
    /// `x`: decode a secret.
    Decode,
    /// `c`: copy the name (handled by the root, never sent on).
    Copy,
}

/// UI → controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtlMsg {
    /// A `:command` from the prompt.
    Command(String),
    /// A row was chosen: `ns/name` (or `name`) with what to do about it.
    Select {
        /// Row key as the table shows it.
        key: String,
        /// The intent.
        intent: Intent,
    },
    /// The view stack now has this many views (views above were popped).
    Depth(usize),
    /// Toggle `managedFields` in the YAML view.
    ToggleManaged,
    /// Connect and open the first view.
    Start,
    /// A time-window key was pressed in the log view.
    LogWindow(crate::logs::Window),
    /// `x` in a secret's detail view: toggle decoded values.
    ToggleDecode,
}

/// Controller → UI. Applied by [`crate::root::Root`] before it handles its next action.
#[derive(Debug)]
pub enum UiCmd {
    /// Push a table view for this (view-unique) GVR.
    PushTable {
        /// View GVR (see `controller::view_gvr`).
        gvr: Gvr,
        /// Crumb title.
        title: String,
    },
    /// Push a text view.
    PushDetail {
        /// Crumb title.
        title: String,
        /// Content.
        text: String,
    },
    /// Push a streaming log view.
    PushLog(crate::logs::SharedLog),
    /// Replace the text of the top detail view.
    SetDetailText(String),
    /// Throw the view stack away; the next push becomes the root view.
    ResetAll,
    /// Update the header.
    Header(k9rs_tui::chrome::HeaderInfo),
    /// Update only the RBAC badge.
    Rbac(Rbac),
    /// Prompt completion words.
    Completions(Vec<String>),
}
