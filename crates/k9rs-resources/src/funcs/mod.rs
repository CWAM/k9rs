//! Computed column and health functions.
//!
//! Every concept (pod status, readiness, node roles, …) is implemented exactly once
//! here and referenced **by name** from descriptors. The tables
//! [`cell_fn`]/[`health_fn`] are the registry used to validate descriptors.

use k9rs_core::{CellValue, Health, Timestamp};
use serde_json::Value;

use crate::metrics::MetricsSample;

mod cluster;
mod common;
mod gitops;
pub use gitops::{APPSET_PAUSED_POLICY, argocd_appset_paused, argocd_auto_sync, flux_suspended};
mod misc;
mod net;
mod node;
pub(crate) mod pod;
pub use pod::purgeable_status;
mod storage;
mod workload;

/// The GPU resources known out of the box (k9s `KnownGPUVendors`).
const GPU_RESOURCES: [&str; 4] = [
    "nvidia.com/gpu",
    "nvidia.com/gpu.shared",
    "amd.com/gpu",
    "gpu.intel.com/i915",
];

static EXTRA_GPU: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());

/// Count these resources in the GPU columns too (`k9s.gpuVendors`). Replaces
/// what an earlier call added.
pub fn set_extra_gpu_resources(names: Vec<String>) {
    *EXTRA_GPU
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = names;
}

/// The first GPU resource of `list` (a resource-name → quantity map) that
/// `wanted` accepts.
fn gpu_value(
    list: &serde_json::Value,
    wanted: impl Fn(&str) -> bool,
) -> Option<&serde_json::Value> {
    let extra = EXTRA_GPU
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    GPU_RESOURCES
        .iter()
        .copied()
        .chain(extra.iter().map(String::as_str))
        .filter(|name| wanted(name))
        .find_map(|name| list.get(name))
}

pub(crate) mod util;

/// Result of a health function: coarse [`Health`] plus the k9s `VALID` message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HealthReport {
    /// Row colouring.
    pub health: Health,
    /// Human readable problem, empty when healthy (the `VALID` column).
    pub message: String,
}

impl HealthReport {
    /// Healthy, no message.
    pub fn ok() -> Self {
        Self {
            health: Health::Ok,
            message: String::new(),
        }
    }

    /// Problem with `message`, coloured `health`.
    pub fn new(health: Health, message: impl Into<String>) -> Self {
        Self {
            health,
            message: message.into(),
        }
    }
}

/// Everything a computed function may read.
#[derive(Debug, Clone, Copy)]
pub struct Ctx<'a> {
    /// The raw object (for containers: the synthetic container object).
    pub obj: &'a Value,
    /// Usage metrics for this object, if any were supplied.
    pub metrics: Option<MetricsSample>,
    /// Pods on this node (node rows only).
    pub pod_count: Option<usize>,
    /// Health already computed for this row (used by the `valid` function).
    pub health: &'a HealthReport,
    /// Server-side Table cells for this row (generic fallback only).
    pub cells: Option<&'a [Value]>,
    /// The pod's requests and limits, when `obj` no longer holds them (a
    /// metrics poll over [`crate::MetricsBase`]).
    pub(crate) resources: Option<pod::Res>,
}

/// A computed cell function.
pub type CellFn = fn(&Ctx<'_>) -> CellValue;
/// A health function.
pub type HealthFn = fn(&Ctx<'_>) -> HealthReport;

/// Look up a computed column function by descriptor name.
pub fn cell_fn(name: &str) -> Option<CellFn> {
    [
        common::CELL_FNS,
        pod::CELL_FNS,
        node::CELL_FNS,
        workload::CELL_FNS,
        net::CELL_FNS,
        storage::CELL_FNS,
        misc::CELL_FNS,
        cluster::CELL_FNS,
        gitops::CELL_FNS,
    ]
    .into_iter()
    .flatten()
    .find(|(n, _)| *n == name)
    .map(|(_, f)| *f)
}

/// Look up a health function by descriptor name.
pub fn health_fn(name: &str) -> Option<HealthFn> {
    [
        pod::HEALTH_FNS,
        node::HEALTH_FNS,
        workload::HEALTH_FNS,
        storage::HEALTH_FNS,
        misc::HEALTH_FNS,
        cluster::HEALTH_FNS,
        gitops::HEALTH_FNS,
    ]
    .into_iter()
    .flatten()
    .find(|(n, _)| *n == name)
    .map(|(_, f)| *f)
}

/// The report of the health function `name` on `obj` alone: no metrics, pod
/// counts or server cells. `None` for an unknown name.
pub(crate) fn report_of(name: &str, obj: &Value) -> Option<HealthReport> {
    let f = health_fn(name)?;
    let health = HealthReport::ok();
    Some(f(&Ctx {
        obj,
        metrics: None,
        pod_count: None,
        health: &health,
        cells: None,
        resources: None,
    }))
}

/// Names of every registered computed function (for docs and schema generation).
pub fn cell_fn_names() -> Vec<&'static str> {
    [
        common::CELL_FNS,
        pod::CELL_FNS,
        node::CELL_FNS,
        workload::CELL_FNS,
        net::CELL_FNS,
        storage::CELL_FNS,
        misc::CELL_FNS,
        cluster::CELL_FNS,
        gitops::CELL_FNS,
    ]
    .into_iter()
    .flatten()
    .map(|(n, _)| *n)
    .collect()
}

pub(crate) use pod::container_objects;

/// Parse an RFC 3339 timestamp value.
pub(crate) fn ts(v: Option<&Value>) -> Option<Timestamp> {
    v?.as_str()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_gpu_resources_are_counted() {
        let list = serde_json::json!({"acme.com/gpu": "2"});
        assert_eq!(gpu_value(&list, |_| true), None);
        set_extra_gpu_resources(vec!["acme.com/gpu".into()]);
        assert_eq!(gpu_value(&list, |_| true), Some(&serde_json::json!("2")));
        set_extra_gpu_resources(Vec::new());
    }

    #[test]
    fn event_last_seen_counts_first_timestamp() {
        // The column and `:pulses` share `k9rs_core::event_time`.
        let event = serde_json::json!({
            "firstTimestamp": "2026-01-01T00:00:00Z",
            "metadata": {"creationTimestamp": "2026-01-02T00:00:00Z"},
        });
        let health = HealthReport::ok();
        let ctx = Ctx {
            obj: &event,
            metrics: None,
            pod_count: None,
            health: &health,
            cells: None,
            resources: None,
        };
        let Some(last_seen) = cell_fn("event_last_seen") else {
            panic!("event_last_seen is registered");
        };
        assert_eq!(
            last_seen(&ctx),
            CellValue::Timestamp("2026-01-01T00:00:00Z".parse().unwrap())
        );
    }
}
