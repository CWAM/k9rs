//! Kubernetes data plane. **No UI dependencies.**
//!
//! # Module layout
//!
//! | Module | Contents |
//! |---|---|
//! | [`kubeconfig`] | [`Kubeconfigs`]: load/merge files and globs, list [`ContextInfo`] (no credentials in `Debug`) |
//! | [`session`] | [`ClusterSession`]: connect with timeouts, server version, default namespace, owns a [`ReflectorManager`] |
//! | [`tls`] | [`TlsOptions`]: opt-in TLS workarounds (X.509 v1 client certificates, no session resumption, exact-CA server match) |
//! | [`reflector`] | [`ReflectorManager`]: shared, ref-counted watches with snapshot-on-subscribe, grace period, cluster-wide → namespaced fallback, metadata-only mode |
//! | [`discovery`] | [`Discovery`]: aggregated discovery, alias resolver, JSON cache, CRD/APIService change watcher |
//! | [`events`] | [`watch_events`], [`watch_object`]: one object's events, one object |
//! | [`fetch`] | [`fetch::get_object`], [`fetch::fetch_table`]: one-shot reads |
//! | [`logs`] | [`LogStreamer`]: pod log streams with resume-on-disconnect and de-duplication |
//! | [`metrics`] | [`MetricsClient`]: `metrics.k8s.io` polling while subscribed |
//! | [`portforward`] | [`PortForwardManager`]: native port-forwards with pod re-resolution, IPv6, saved forwards |
//! | [`rbac`] | [`AccessCache`]: cached `SelfSubjectAccessReview` |
//! | [`ops`] | Mutating operations: delete, scale, restart, drain, server-side apply, … |
//! | [`exec`] | Native exec/attach, PTY bridge, node shell pods, `kubectl` fallback helpers |
//! | [`error`] | [`Error`] |
//!
//! Design: `docs/adr/0001-watch-driven-data-plane.md`. Raw objects travel as
//! `serde_json::Value` ([`k9rs_core::WatchEvent`]); no kube types leak to the UI.
//! Background tasks are owned by their handle (subscription, watcher, manager)
//! and aborted on drop. No blocking calls run on the async runtime.

pub mod discovery;
pub mod error;
pub mod events;
pub mod exec;
pub mod fetch;
pub mod kubeconfig;
pub mod logs;
pub mod metrics;
pub mod openapi;
pub mod ops;
pub mod portforward;
pub mod rbac;
pub mod reflector;
pub mod session;
mod swap;
pub mod tls;
mod util;

pub use discovery::{ApiResourceInfo, Discovery, DiscoveryChanged, DiscoveryWatcher};
pub use error::{Error, Result};
pub use events::{watch_events, watch_object};
pub use exec::{
    ExecError, ExecSession, ExitStatus, NodeShell, ShellCommand, ShellPodConfig,
    attach_interactive, create_node_shell, delete_node_shell, exec_interactive,
    kubectl_attach_argv, kubectl_exec_argv, node_shell_pod_spec, run_pty_bridge,
};
pub use kubeconfig::{ContextFingerprint, ContextInfo, Kubeconfigs, SkippedKubeconfig};
pub use logs::{
    LogConn, LogEnd, LogEvent, LogOptions, LogSource, LogStream, LogStreamer, LogTarget, PodQuery,
};
pub use metrics::{
    MetricsClient, MetricsConfig, MetricsState, MetricsSubscription, MetricsTarget, NodeMetrics,
    PodMetrics,
};
pub use openapi::{OpenApiCache, fetch_openapi};
pub use ops::{OpError, OpOutcome};
pub use portforward::{
    ForwardError, ForwardEvent, ForwardId, ForwardInfo, ForwardState, ForwardTarget,
    PortAnnotation, PortForwardConfig, PortForwardManager, PortForwardSpec, PortRef,
    ReconnectPolicy, SavedForward, parse_port_annotation, pick_pod, target_port,
};
pub use rbac::{AccessCache, PermissionWatcher, watch_permissions};
pub use reflector::{ReflectorConfig, ReflectorManager, ScopeKey, SharedEvent, SharedSubscription};
pub use session::{ClusterSession, ConnectOptions, ServerVersion, Subscription, TerminalGate};
pub use swap::ClientSwapper;
pub use tls::TlsOptions;
