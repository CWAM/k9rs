//! `kubectl describe` style text for any object: the one owner of "describe",
//! used by the TUI (`d`) and the MCP server.
//!
//! [`describe`] picks a per-kind describer by [`Gvr`] and falls back to a
//! generic one (CRDs and everything else). Secret values are never written.
//!
//! The layout of the output (section order, labels and columns) is derived from
//! kubectl's describers (<https://github.com/kubernetes/kubectl>, tag v0.35.0,
//! `pkg/describe/describe.go`), rewritten in Rust and changed. Copyright The
//! Kubernetes Authors, Apache-2.0. This applies to the files in `describe/`.
//! See `NOTICE` in this crate.

// `wildcard_imports` fires in the lib build but not in the lib test build (the
// writer is the describers' shared vocabulary), so `expect` would be unfulfilled in one.
#![allow(clippy::wildcard_imports)]

use k9rs_core::{Gvr, Related, Timestamp};
use serde_json::Value;

mod config;
mod generic;
mod misc;
mod network;
mod node;
mod pod;
mod rbac;
mod storage;
mod workload;
mod writer;

use writer::Out;

/// What every describer reads.
struct Cx<'a> {
    obj: &'a Value,
    related: &'a Related,
    now: Timestamp,
}

/// The description of `obj` (a `gvr` object) followed by its events. `now` is
/// what ages are measured from.
pub fn describe(gvr: &Gvr, obj: &Value, related: &Related, now: Timestamp) -> String {
    let mut text = describe_object(gvr, obj, related, now);
    text.push_str(&describe_events(related, now));
    text
}

/// [`describe`] without the events section.
pub fn describe_object(gvr: &Gvr, obj: &Value, related: &Related, now: Timestamp) -> String {
    let cx = Cx { obj, related, now };
    let mut out = Out::default();
    let describer: fn(&Cx<'_>, &mut Out) = match (gvr.group.as_str(), gvr.resource.as_str()) {
        ("", "pods") => pod::pod,
        ("apps", "deployments") => workload::deployment,
        ("apps", "replicasets") | ("", "replicationcontrollers") => workload::replica_set,
        ("apps", "statefulsets") => workload::stateful_set,
        ("apps", "daemonsets") => workload::daemon_set,
        ("batch", "jobs") => workload::job,
        ("batch", "cronjobs") => workload::cron_job,
        ("", "services") => network::service,
        ("networking.k8s.io", "ingresses") => network::ingress,
        ("", "nodes") => node::node,
        ("", "namespaces") => config::namespace,
        ("", "configmaps") => config::config_map,
        ("", "secrets") => config::secret,
        ("", "serviceaccounts") => config::service_account,
        ("", "persistentvolumeclaims") => storage::claim,
        ("", "persistentvolumes") => storage::volume,
        ("rbac.authorization.k8s.io", "roles" | "clusterroles") => rbac::role,
        ("rbac.authorization.k8s.io", "rolebindings" | "clusterrolebindings") => rbac::binding,
        ("autoscaling", "horizontalpodautoscalers") => misc::autoscaler,
        ("" | "events.k8s.io", "events") => misc::event,
        _ => generic::generic,
    };
    describer(&cx, &mut out);
    out.finish()
}

/// The `Events:` section, with kubectl's columns.
pub fn describe_events(related: &Related, now: Timestamp) -> String {
    let mut out = Out::default();
    misc::events(related, now, &mut out);
    out.finish()
}
