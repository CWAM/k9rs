//! Domain types shared by every k9rs crate.
//!
//! This crate performs **no cluster I/O** (only [`fs`] touches files) and has **no UI dependencies**. It defines the
//! contracts between the data plane (`k9rs-kube`), the rendering layer
//! (`k9rs-resources`), the UI (`k9rs-tui`) and the application (`k9rs`):
//!
//! | Module | Contract |
//! |---|---|
//! | [`gvr`] | [`Gvr`] resource identity and [`Scope`] |
//! | [`object`] | [`ObjectKey`] identity of one object, [`PackedObject`] one at rest |
//! | [`quantity`] | [`Quantity`] Kubernetes quantity (nano-unit `i128`, k9s formatters) |
//! | [`value`] | [`CellValue`] typed table cell with a total order |
//! | [`table`] | [`ColumnSpec`], [`Row`], [`Health`], [`Delta`] |
//! | [`event`] | [`WatchEvent`] raw per-subscription stream, [`ConnState`], [`event_time`] |
//! | [`related`] | [`Related`] objects shown along with one object by `describe` |
//! | [`json`] reading raw objects: identity, type meta, YAML |
//! | [`fs`] home expansion and atomic file replacement |
//! | [`text`] | [`escape_untrusted`] control, bidi and zero-width characters made visible |
//! | [`action`] | [`Action`] terminal-agnostic TEA messages |
//! | [`error`] | [`Error`] |
//!
//! `serde_json` is a dependency on purpose: raw Kubernetes objects travel from
//! `k9rs-kube` to `k9rs-resources` as [`serde_json::Value`], so neither side needs
//! the other's types.

pub mod action;
pub mod error;
pub mod event;
pub mod fs;
pub mod gvr;
pub mod json;
pub mod object;
pub mod quantity;
pub mod related;
pub mod table;
pub mod text;
pub mod value;

pub use action::{Action, Key, KeyCode, MouseAction};
pub use error::Error;
pub use event::{ConnState, WatchEvent, event_time};
pub use gvr::{Gvr, Scope};
pub use object::{ObjectKey, PackedObject};
pub use quantity::Quantity;
pub use related::Related;
pub use table::{Align, ColumnKind, ColumnSpec, Delta, Health, Labels, Row, sort_rows};
pub use text::{escape_untrusted, is_hidden_char};
pub use value::CellValue;

/// Re-exported time types so downstream crates agree on one time library.
pub use jiff::{SignedDuration, Timestamp};
