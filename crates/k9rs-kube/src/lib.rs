//! Kubernetes data plane. **No UI dependencies.**
//!
//! # Module layout
//!
//! | Module | Contents |
//! |---|---|
//! | [`kubeconfig`] | [`Kubeconfigs`]: load/merge files and globs, list [`ContextInfo`] (no credentials in `Debug`) |
//! | [`session`] | [`ClusterSession`]: connect with timeouts, server version, default namespace, owns a [`ReflectorManager`] |
//! | [`reflector`] | [`ReflectorManager`]: shared, ref-counted watches with snapshot-on-subscribe, grace period, cluster-wide → namespaced fallback, metadata-only mode |
//! | [`discovery`] | [`Discovery`]: aggregated discovery, alias resolver, JSON cache, CRD/APIService change watcher |
//! | [`fetch`] | [`fetch::get_object`], [`fetch::fetch_table`]: one-shot reads |
//! | [`logs`] | [`LogStreamer`]: pod log streams with resume-on-disconnect and de-duplication |
//! | [`metrics`] | [`MetricsClient`]: `metrics.k8s.io` polling while subscribed |
//! | [`rbac`] | [`AccessCache`]: cached `SelfSubjectAccessReview` |
//! | [`ops`] | Mutating operations: delete, scale, restart, drain, server-side apply, … |
//! | [`error`] | [`Error`] |
//!
//! Design: `docs/adr/0001-watch-driven-data-plane.md`. Raw objects travel as
//! `serde_json::Value` ([`k9rs_core::WatchEvent`]); no kube types leak to the UI.
//! Background tasks are owned by their handle (subscription, watcher, manager)
//! and aborted on drop. No blocking calls run on the async runtime.

pub mod discovery;
pub mod error;
pub mod fetch;
pub mod kubeconfig;
pub mod logs;
pub mod metrics;
pub mod ops;
pub mod rbac;
pub mod reflector;
pub mod session;
mod util;

pub use discovery::{ApiResourceInfo, Discovery, DiscoveryChanged, DiscoveryWatcher};
pub use error::{Error, Result};
pub use kubeconfig::{ContextInfo, Kubeconfigs};
pub use logs::{
    LogConn, LogEnd, LogEvent, LogOptions, LogSource, LogStream, LogStreamer, LogTarget,
};
pub use metrics::{
    MetricsClient, MetricsConfig, MetricsState, MetricsSubscription, MetricsTarget, NodeMetrics,
    PodMetrics,
};
pub use ops::{OpError, OpOutcome};
pub use rbac::AccessCache;
pub use reflector::{ReflectorConfig, ReflectorManager, ScopeKey, SharedSubscription};
pub use session::{ClusterSession, ConnectOptions, ServerVersion, Subscription};
