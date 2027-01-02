//! The k9rs application: CLI, startup, the controller that joins the data
//! plane (`k9rs-kube`), rendering (`k9rs-resources`) and the UI (`k9rs-tui`).
//!
//! Data flow: `Root` (UI) → [`msg::CtlMsg`] → [`controller::AppController`]
//! → per-view [`live`] task → `Action::{SetColumns, TableDelta}` → `Root`.

#![expect(
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_self,
    clippy::format_push_string,
    clippy::duration_suboptimal_units,
    clippy::match_same_arms,
    reason = "app wiring: long dispatch functions and handler signatures are kept as they are"
)]

pub mod actions;
pub mod capacity_view;
pub mod cli;
pub mod clipboard;
pub mod cluster;
pub mod command;
pub mod config_errors;
pub mod controller;
pub mod cp;
pub mod create;
pub mod debug;
pub mod degraded;
pub mod diff_view;
pub mod drafts;
pub mod drill;
pub mod editor;
pub mod event_marks;
pub mod events_tab;
pub mod favorites;
pub mod helm_view;
pub mod history;
pub mod hotkeys;
pub mod import_ui;
pub mod jumps;
pub mod keys;
pub mod kubeconfig_watch;
pub mod live;
pub mod live_diff;
pub mod logs;
pub mod msg;
pub mod multi;
pub mod nsstate;
pub mod palette;
pub mod pf;
pub mod pipe;
pub mod plugin_exec;
pub mod prefs;
pub mod pulses;
mod purge;
pub mod root;
pub mod secret;
pub mod shell;
pub mod signals;
pub mod startup;
pub mod terminal_title;
pub mod theme_setup;
mod trend;
pub mod user_config;
pub mod why_view;
pub mod xray;

#[cfg(test)]
mod testutil;
