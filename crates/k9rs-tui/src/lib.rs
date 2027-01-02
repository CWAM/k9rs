//! Ratatui-based UI for k9rs, structured as a TEA (The Elm Architecture) loop.
//!
//! * [`App`] owns the event loop: crossterm events, the action channel, a tick
//!   timer and a render timer are multiplexed with `tokio::select!`. Rendering
//!   happens only when the state is *dirty*.
//! * [`Component`] is the unit of UI: it reacts to [`k9rs_core::Action`]s (returning
//!   follow-up actions) and draws itself.
//! * [`input`] is the only place that knows crossterm event types; everything
//!   else speaks `k9rs_core::Action`.
//! * [`terminal`] sets up and restores the terminal, including on panic.
//!
//! This crate has **no kube dependency**: data arrives as
//! [`k9rs_core::Action::TableDelta`].

#![expect(
    clippy::return_self_not_must_use,
    clippy::many_single_char_names,
    reason = "builder methods return self without must_use; rendering math uses short names"
)]

pub mod app;
pub mod charts;
pub mod chrome;
pub mod color;
pub mod component;
pub mod detail;
pub mod dialog;
pub mod findings;
pub mod home;
pub mod input;
pub mod jobs;
pub mod keymap;
pub mod layout;
pub mod log_jaq;
pub mod log_json;
pub mod log_view;
pub mod palette;
pub mod prompt;
mod row_index;
pub mod schema_view;
pub mod shell;
pub mod syntax;
pub mod table_view;
pub mod terminal;
pub mod theme;
pub mod tree_view;
pub mod view_stack;
pub mod widgets;

pub use app::{App, LiveOptions, Tuner};
pub use color::ColorMode;
pub use component::{Component, KeyHint, Selection};
pub use detail::{DetailFeed, DetailUpdate, DetailView, Highlighter};
pub use dialog::{
    ColumnsDialog, ConfirmDialog, Dialog, DialogEvent, DialogValue, FieldKind, FieldSpec,
    InputDialog, PickerDialog, ProgressDialog, ProgressLines, TypeNameDialog,
};
pub use findings::FindingsView;
pub use home::Home;
pub use keymap::{Context, KeySpec, Keymap, Preset};
pub use layout::{LayoutOp, PaneId, Split};
pub use log_view::{LogLine, LogStatus, LogView, LogViewConfig};
pub use prompt::{Prompt, PromptMode};
pub use row_index::ordered_rows;
pub use schema_view::{SchemaView, SharedSchema};
pub use shell::Shell;
pub use table_view::{SortProbe, TableView};
pub use theme::Theme;
pub use tree_view::{Refused, TreeView};
pub use view_stack::ViewStack;
