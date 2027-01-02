//! Mutating actions in the app: key → action table → dialogs → `k9rs_kube::ops`.
//!
//! The UI root forwards every key the table does not bind as
//! [`CtlMsg::Key`](crate::msg::CtlMsg::Key) together with the table's selection.
//! The controller turns that into a [`ViewCtx`] and calls
//! [`ActionService::on_key`], which runs the whole flow on a background task:
//!
//! 1. resolve what is available for the view with
//!    [`k9rs_resources::actions::available_actions`] (RBAC answers come from the
//!    cached `AccessCache`; read-only mode is applied *there*, nowhere else);
//! 2. find the action or plugin bound to the key; disabled actions explain why
//!    in the flash line, mutating keys in read-only mode say so;
//! 3. ask the user through modal dialogs ([`Io::ask`] sends a
//!    [`UiCmd::Dialog`] and awaits the answer the root sends back as
//!    [`CtlMsg::Dialog`](crate::msg::CtlMsg::Dialog));
//! 4. call the matching `ops` function and report [`OpOutcome`]/[`OpError`](k9rs_kube::OpError) in the
//!    flash line.
//!
//! Flows are plain `async fn`s over [`Io`], so tests drive them with a fake API
//! server and answer dialogs programmatically.

#[cfg(doc)]
use crate::msg::UiCmd;
#[cfg(doc)]
use k9rs_kube::ops::OpOutcome;

mod bindings;
mod confirm;
mod delete;
mod dispatch;
mod drain;
mod gitops;
mod hints;
mod image;
mod io;
mod keymap;
mod rollout;
mod run;
mod runtime;
mod scale;
mod service;
mod suspend;
mod targets;
mod view_ctx;

pub use bindings::{Override, overridden};
pub(crate) use dispatch::no_row;
pub use drain::drain_progress;
pub use image::containers_of;
pub use io::{DialogBroker, Io, one_line};
pub(crate) use keymap::single_key;
pub use keymap::{table_keymap, table_keymap_for};
pub use runtime::Runtime;
pub use service::ActionService;
pub use suspend::{InlineSuspend, Suspend, TuiSuspend, suspended};
pub use targets::Target;
pub use view_ctx::{ViewCtx, generic_descriptor, resolve_actions};
