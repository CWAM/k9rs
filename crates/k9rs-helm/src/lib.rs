//! Helm release browsing for k9rs.
//!
//! Helm (v3) stores each release revision as a Secret (default) or `ConfigMap`
//! named `sh.helm.release.v1.<name>.v<rev>`, labelled `owner=helm`. The payload
//! (`data.release`) is gzip'd JSON and can be large. k9s downloads and decodes
//! every revision on every refresh (k9s #4375); k9rs instead:
//!
//! 1. watches **metadata only** and builds a [`ReleaseIndex`] from labels
//!    ([`index`]), without touching payloads;
//! 2. decodes **lazily** ([`decode`]) and only what a view needs, memoised by a
//!    [`DecodeCache`] keyed on `(namespace, name, resourceVersion)`.
//!
//! Failed / pending / superseded revisions are indexed like any other (k9s #1841).
//!
//! # List view choice
//! The release list shows the *latest* revision per release. CHART and
//! APP VERSION need the payload, so exactly one decode per release is done (the
//! latest revision), bounded by the number of releases and cached by
//! resourceVersion. Rows built without a decoded release (not yet loaded, or a
//! corrupt payload) fall back to label-only data and show `-` for those columns.
//!
//! # No kube dependency
//! Objects arrive as [`serde_json::Value`]. Native rollback/uninstall are out of
//! scope; see [`cli`] (the documented ADR-0004 exception: shell out to `helm`).

pub mod cli;
pub mod content;
pub mod decode;
pub mod index;
pub mod release;
pub mod rows;

pub use cli::{HelmAction, helm_available, helm_cli_argv};
pub use content::{diff, hooks, manifest, notes, values};
pub use decode::{DecodeCache, DecodeError, decode_release};
pub use index::{Driver, ReleaseId, ReleaseIndex, ReleaseMeta, Status};
pub use release::{Chart, ChartMetadata, Hook, Info, Release};
