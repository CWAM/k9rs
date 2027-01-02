//! Messages between the UI root and the controller.

use crate::actions::Override;
use k9rs_core::{Gvr, Key, ObjectKey};
use k9rs_tui::chrome::Rbac;
use k9rs_tui::layout::Layout;
use k9rs_tui::{Dialog, DialogValue, KeyHint, LayoutOp, PaneId, Selection};

use crate::keys::Press;

/// The identity of a view, assigned by the controller when it pushes it
/// ([`UiCmd::Tag`]). The UI and the controller name views by it, so that a
/// message or a late result about a view that is gone is dropped.
pub type ViewId = u64;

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
    /// `shift-e`: the object's events.
    Events,
    /// `o`: the node a pod runs on.
    ShowNode,
    /// `f`: the port-forwards, when the object has one.
    ShowForwards,
    /// `shift-j`: the object's owner.
    JumpOwner,
    /// `z`: the replica sets of a deployment.
    ReplicaSets,
    /// `u`: what uses a config map, secret, service account and the like.
    UsedBy,
    /// `shift-y`: why the object is not healthy.
    Why,
    /// `shift-t`: the object's state changes this session.
    Timeline,
    /// `c`: copy the name (handled by the root, never sent on).
    Copy,
}

/// UI → controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtlMsg {
    /// A config file changed (`ui.reactive`).
    ConfigChanged,
    /// A `:command` from the prompt.
    Command(String),
    /// The tabs and panes changed. Everything sent after this is about the
    /// focused pane; panes no longer listed are gone.
    Layout {
        /// The new arrangement.
        layout: Layout,
        /// A pane that was just made, and the command to open in it (`None`:
        /// the view the user came from).
        open: Option<(PaneId, Option<String>)>,
    },
    /// A hot key of `hotkeys.yaml`.
    Hotkey {
        /// The command, variables filled in.
        command: String,
        /// Keep the views below.
        keep_history: bool,
    },
    /// A row was chosen: `ns/name` (or `name`) with what to do about it.
    Select {
        /// Row key as the table shows it.
        key: String,
        /// The intent.
        intent: Intent,
    },
    /// The user closed these views (those without an identity are left out).
    Closed(Vec<ViewId>),
    /// A message about the view it was sent from: it is dropped when that view
    /// is no longer the controller's top one.
    On {
        /// The view the user was looking at.
        view: ViewId,
        /// What was asked of it.
        msg: Box<CtlMsg>,
    },
    /// Toggle `managedFields` in the YAML view.
    ToggleManaged,
    /// Enter on a tree node.
    Node(ObjectKey),
    /// Enter on a line of the why view that names another object.
    Open(ObjectKey),
    /// `w`: show the top table's kind in this namespace.
    Warp(String),
    /// `shift-d` in a YAML view: diff against last-applied.
    ToggleDiff,
    /// The explain key: the schema of the view's kind. Names the row under
    /// the cursor, if there is one.
    Explain(Option<String>),
    /// `a` in a helm values view: all / user values.
    ToggleValues,
    /// The filter and cursor of the top table, sent before a navigation.
    Snapshot {
        /// `/` filter text.
        filter: String,
        /// The row under the cursor.
        selected: Option<ObjectKey>,
    },
    /// `[`: back in the history.
    Back,
    /// `]`: forward in the history.
    Forward,
    /// `-`: back to the view shown before this one, and back again.
    LastView,
    /// `alt-1`…`alt-9`: switch to the context pinned in this slot (from 0).
    PinnedContext(usize),
    /// `ctrl-p`: open the command palette.
    Palette {
        /// Footer hints of the current view (its actions and plugins).
        hints: Vec<KeyHint>,
    },
    /// `ctrl-s` in the filter prompt.
    SaveFilter(String),
    /// The columns of a resource's tables were chosen (`None`: the default).
    SaveColumns {
        /// The resource (plural).
        resource: String,
        /// The choice.
        layout: Option<k9rs_config::state::ColumnLayout>,
    },
    /// `shift-h` hid or showed the completed rows of a resource.
    HideCompleted {
        /// The resource (plural).
        resource: String,
        /// Now hidden.
        hide: bool,
    },
    /// Enter on the namespaces table with several rows marked.
    Namespaces(Vec<String>),
    /// Connect and open the first view.
    Start,
    /// A kubeconfig file (or one next to it) changed.
    KubeconfigChanged,
    /// A time-window key was pressed in the log view.
    LogWindow(crate::logs::Window),
    /// `x` in a secret's detail view: toggle decoded values.
    ToggleDecode,
    /// Esc while an action was still being prepared: forget it.
    CancelAction,
    /// A key the top table did not consume: the controller looks it up in the
    /// action table and the plugins of the view.
    Key {
        /// The key and what it may reach.
        press: Press,
        /// What the view had selected when it was pressed.
        selection: Selection,
    },
    /// The answer to a dialog opened with [`UiCmd::Dialog`]; `None` = cancelled.
    Dialog {
        /// Token of the dialog.
        token: u64,
        /// The answer.
        value: Option<DialogValue>,
    },
}

/// Controller → UI. Applied by [`crate::root::Root`] before it handles its next action.
#[derive(Debug)]
pub enum UiCmd {
    /// The view commands that follow are for this pane, focused or not.
    Target(PaneId),
    /// Change the tabs and panes, as the key for it would.
    Layout {
        /// What to do.
        op: LayoutOp,
        /// The command to run in the new pane.
        then: Option<String>,
    },
    /// Replace the tabs and panes (restored, or closed by the controller).
    SetLayout(Layout),
    /// Filter the table just pushed.
    SetFilter(String),
    /// How the TUI looks (changes with the context and the config file).
    Prefs(crate::prefs::Prefs),
    /// The configured sort of an open table changed.
    Resort {
        /// The table.
        view: Gvr,
        /// The column.
        column: String,
        /// Descending.
        newest_first: bool,
    },
    /// `keymap.yaml` or the preset was read again.
    Keys(std::sync::Arc<crate::keys::Keys>),
    /// `enableMouse` as the configuration now says.
    Mouse(bool),
    /// The hot keys in effect (they depend on the context).
    Hotkeys(std::sync::Arc<crate::hotkeys::Hotkeys>),
    /// Identifies the view pushed next in this pane. The push is refused (and
    /// answered with [`CtlMsg::Closed`]) when the view it belongs on is gone.
    Tag {
        /// The new view.
        id: ViewId,
        /// The view it was opened from.
        under: Option<ViewId>,
        /// The view it takes the place of.
        replaces: Option<ViewId>,
    },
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
    /// Open the `:` prompt with this text typed (a command that needs arguments).
    OpenPrompt(String),
    /// Push the `:pulses` view.
    PushPulses(crate::pulses::SharedPulses),
    /// Push the `:capacity` view.
    PushCapacity(crate::capacity_view::SharedCapacity),
    /// Push a text view with a diff gutter.
    PushDiff {
        /// Crumb title.
        title: String,
        /// Content.
        text: String,
        /// One marker per line.
        gutter: crate::diff_view::Gutter,
        /// Later content, for a live diff.
        feed: Option<k9rs_tui::DetailFeed>,
    },
    /// Replace the top detail view by a diff.
    SetDiff {
        /// The view meant; nothing happens when another one is on top.
        view: Option<ViewId>,
        /// Content.
        text: String,
        /// One marker per line.
        gutter: crate::diff_view::Gutter,
        /// Later content.
        feed: k9rs_tui::DetailFeed,
    },
    /// Push an xray tree.
    PushTree(crate::xray::SharedTree),
    /// Push the schema browser of `:explain`.
    PushSchema(k9rs_tui::SharedSchema),
    /// Push the why view of an object.
    PushWhy(crate::why_view::SharedWhy),
    /// Push the timeline of an object.
    PushTimeline(Box<crate::why_view::TimelineView>),
    /// Replace the text of the top detail view.
    SetDetailText {
        /// The view meant; nothing happens when another one is on top.
        view: Option<ViewId>,
        /// The new text.
        text: String,
    },
    /// Throw the view stack away; the next push becomes the root view.
    ResetAll,
    /// Update the header.
    Header(k9rs_tui::chrome::HeaderInfo),
    /// Drop this view and whatever is above it, if it is still there.
    PopView(ViewId),
    /// Use this theme for the chrome and every view pushed from now on.
    Theme(Box<k9rs_tui::Theme>),
    /// How to open the table pushed next.
    PrepareTable {
        /// Filter to start with (empty: none).
        filter: String,
        /// The filter is the configured default of the kind.
        is_default: bool,
        /// Row to select (`namespace`, `name`).
        selected: Option<(Option<String>, String)>,
        /// Saved filters of the kind.
        saved: Vec<String>,
        /// Completed rows are hidden for the kind.
        hide_completed: bool,
        /// The columns chosen for the kind.
        columns: Option<k9rs_config::state::ColumnLayout>,
    },
    /// The saved filters of the top view changed.
    SavedFilters(Vec<String>),
    /// Handle this key as if it was pressed (a palette action).
    Replay(Key),
    /// Keys of the table view `view` that belong to `override: true` plugins,
    /// so the root must not give them their built-in meaning.
    Overrides {
        /// The view's unique GVR.
        view: Gvr,
        /// The plugin shortcuts.
        keys: Vec<Override>,
    },
    /// An action is being prepared (`true`) or is no longer (`false`). While it
    /// is, keys are dropped so they cannot hit the table behind a coming dialog.
    Busy(bool),
    /// Read-only mode was switched.
    ReadOnly(bool),
    /// The table pushed next reports its sort here.
    SortProbe(k9rs_tui::SortProbe),
    /// Sort the table pushed next by this column.
    PrepareSort {
        /// Column name.
        column: String,
        /// Latest timestamp first.
        newest_first: bool,
    },
    /// Update only the RBAC badge.
    Rbac(Rbac),
    /// Prompt completion words.
    Completions(Vec<String>),
    /// Show a modal dialog; answer with [`CtlMsg::Dialog`].
    Dialog {
        /// Token to answer with.
        token: u64,
        /// The dialog.
        dialog: Box<dyn Dialog>,
    },
    /// Take the dialog with this token away (a job it watched has ended).
    CloseDialog(u64),
    /// Footer hints (actions and plugins) of the table view `view`.
    Hints {
        /// The view's unique GVR.
        view: Gvr,
        /// Hints to show after the view's own.
        hints: Vec<KeyHint>,
    },
}
