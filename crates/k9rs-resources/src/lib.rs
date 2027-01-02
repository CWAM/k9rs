//! Descriptor-driven resource rendering (ADR-0002). **No kube dependency**:
//! objects arrive as [`serde_json::Value`], rows leave as
//! [`k9rs_core::Row`].
//!
//! * [`Descriptor`] / [`ColumnDef`] — the YAML-loadable model; built-ins live in
//!   `descriptors/builtin.yaml`, user columns use the same syntax.
//! * [`funcs`] — the computed functions, the only place each concept
//!   (pod status, readiness, node roles, …) is implemented.
//! * [`Registry`] — built-ins merged with user `views.yaml` columns.
//! * [`MetricsSet`] — optional usage metrics joined into CPU/MEM columns.
//! * [`ServerTable`] — generic fallback for kinds without a descriptor.
//! * [`jsonpath`] — the small path language for custom columns.
//! * [`describe`] — `kubectl describe` style text for any object.
//! * [`template`] — the Go template subset of k9s `jumps.yaml`.
//! * [`explain`] — `kubectl explain`: a kind's schema from OpenAPI v3.
//!
//! Adding a kind = one descriptor entry.

#![expect(
    clippy::doc_markdown,
    clippy::similar_names,
    clippy::match_same_arms,
    clippy::assigning_clones,
    clippy::format_push_string,
    clippy::map_unwrap_or,
    reason = "descriptor tables repeat similar names and arms; render helpers append text"
)]

pub mod actions;
pub mod capacity;
pub mod describe;
pub mod descriptor;
pub mod diff;
pub mod explain;
pub mod funcs;
pub mod jsonpath;
pub mod metrics;
pub mod owners;
pub mod printer;
pub mod redact;
pub mod registry;
pub mod strip;
pub mod table;
pub mod template;
pub mod timeline;
pub mod tree;
pub mod usedby;
pub mod why;

pub use actions::{
    ActionDef, ActionState, Confirm, DisabledReason, available_actions, high_blast_radius,
};
pub use descriptor::{
    AlignDef, Capability, ColumnDef, ColumnSource, ColumnType, DataSource, Descriptor,
    DescriptorError, Enter, MetricsBase, RenderCtx, When, cell_matches_kind,
};
pub use funcs::{HealthReport, cell_fn_names, purgeable_status};
pub use metrics::{MetricsSample, MetricsSet, node_usage, pod_usage};
pub use printer::descriptor_from_crd;
pub use registry::{Registry, UserColumns};
pub use strip::strip_managed_fields;
pub use table::{ServerColumn, ServerRow, ServerTable};
pub use tree::{EdgeKind, OwnerGraph, TreeNode};
