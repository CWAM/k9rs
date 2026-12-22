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
mod misc;
mod net;
mod node;
mod pod;
mod storage;
mod workload;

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
    ]
    .into_iter()
    .flatten()
    .find(|(n, _)| *n == name)
    .map(|(_, f)| *f)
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
