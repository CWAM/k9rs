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

pub mod app;
pub mod component;
pub mod home;
pub mod input;
pub mod terminal;

pub use app::App;
pub use component::Component;
pub use home::Home;
