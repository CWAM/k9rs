//! Nodes.
//!
//! Ported to Rust, with changes, from k9s (<https://github.com/derailed/k9s>, commit
//! 8aff312), `internal/render/node.go`.
//! Copyright Authors of K9s, Apache-2.0. See `NOTICE` in this crate.

use k9rs_core::{CellValue, Health, Quantity};
use serde_json::Value;

use super::util::{NA, NONE, arr_at, field_str, qty_at, text};
use super::{CellFn, Ctx, HealthFn, HealthReport};

const ROLE_PREFIX: &str = "node-role.kubernetes.io/";
const ROLE_SUFFIX: &str = "kubernetes.io/role";

/// Sorted status words: `Ready`/`NotReady` plus `SchedulingDisabled`.
fn statuses(node: &Value) -> Vec<&'static str> {
    let mut out = Vec::with_capacity(2);
    let ready = arr_at(node, "/status/conditions")
        .iter()
        .find(|c| field_str(c, "type") == "Ready");
    out.push(match ready {
        Some(c) if field_str(c, "status") == "True" => "Ready",
        Some(_) => "NotReady",
        None => "Unknown",
    });
    if node
        .pointer("/spec/unschedulable")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        out.push("SchedulingDisabled");
    }
    out.sort_unstable();
    out
}

fn node_status(c: &Ctx<'_>) -> CellValue {
    text(statuses(c.obj).join(","))
}

fn node_roles(c: &Ctx<'_>) -> CellValue {
    let mut roles: Vec<&str> = Vec::new();
    if let Some(l) = c.obj.pointer("/metadata/labels").and_then(Value::as_object) {
        for (k, v) in l {
            if let Some(r) = k.strip_prefix(ROLE_PREFIX) {
                if !r.is_empty() {
                    roles.push(r);
                }
            } else if let (true, Some(v)) = (
                k.ends_with(ROLE_SUFFIX),
                v.as_str().filter(|v| !v.is_empty()),
            ) {
                roles.push(v);
            }
        }
    }
    roles.sort_unstable();
    text(if roles.is_empty() {
        NONE.to_owned()
    } else {
        roles.join(",")
    })
}

fn node_taints(c: &Ctx<'_>) -> CellValue {
    CellValue::Int(i64::try_from(arr_at(c.obj, "/spec/taints").len()).unwrap_or(i64::MAX))
}

fn address(node: &Value, kind: &str) -> CellValue {
    let ip = arr_at(node, "/status/addresses")
        .iter()
        .rfind(|a| field_str(a, "type") == kind)
        .map_or("", |a| field_str(a, "address"));
    text(if ip.is_empty() { NONE } else { ip })
}

fn node_internal_ip(c: &Ctx<'_>) -> CellValue {
    address(c.obj, "InternalIP")
}

fn node_external_ip(c: &Ctx<'_>) -> CellValue {
    address(c.obj, "ExternalIP")
}

fn node_pods(c: &Ctx<'_>) -> CellValue {
    c.pod_count.map_or(CellValue::Missing, |n| {
        CellValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
    })
}

fn node_cpu_alloc(c: &Ctx<'_>) -> CellValue {
    CellValue::Quantity(qty_at(c.obj, "/status/allocatable/cpu"))
}

fn node_mem_alloc(c: &Ctx<'_>) -> CellValue {
    CellValue::Quantity(qty_at(c.obj, "/status/allocatable/memory"))
}

fn node_ephemeral_alloc(c: &Ctx<'_>) -> CellValue {
    CellValue::Quantity(qty_at(c.obj, "/status/allocatable/ephemeral-storage"))
}

fn pct(used: Option<Quantity>, total: Quantity) -> CellValue {
    used.and_then(|u| u.percent_of(total))
        .map_or(CellValue::Missing, |p| CellValue::Percent(p.floor()))
}

fn node_cpu_pct(c: &Ctx<'_>) -> CellValue {
    pct(
        c.metrics.map(|m| m.cpu),
        qty_at(c.obj, "/status/allocatable/cpu"),
    )
}

fn node_mem_pct(c: &Ctx<'_>) -> CellValue {
    pct(
        c.metrics.map(|m| m.memory),
        qty_at(c.obj, "/status/allocatable/memory"),
    )
}

/// GPU count at `/status/<list>/<vendor key>`; `shared` selects the `*.shared` key.
fn gpu(node: &Value, list: &str, shared: bool) -> CellValue {
    let Some(map) = node
        .pointer(&format!("/status/{list}"))
        .filter(|m| m.is_object())
    else {
        return text(NA);
    };
    let n = super::gpu_value(map, |k| k.ends_with("shared") == shared)
        .and_then(Value::as_str)
        .and_then(|s| Quantity::parse(s).ok())
        .map_or(0, Quantity::as_bytes);
    text(if n == 0 { NA.to_owned() } else { n.to_string() })
}

fn node_gpu_alloc(c: &Ctx<'_>) -> CellValue {
    gpu(c.obj, "allocatable", false)
}
fn node_gpu_cap(c: &Ctx<'_>) -> CellValue {
    gpu(c.obj, "capacity", false)
}
fn node_gpu_shared_alloc(c: &Ctx<'_>) -> CellValue {
    gpu(c.obj, "allocatable", true)
}
fn node_gpu_shared_cap(c: &Ctx<'_>) -> CellValue {
    gpu(c.obj, "capacity", true)
}

fn node_health(c: &Ctx<'_>) -> HealthReport {
    let ss = statuses(c.obj);
    if !ss.contains(&"Ready") {
        return HealthReport::new(Health::Error, "node is not ready");
    }
    if ss.contains(&"SchedulingDisabled") {
        return HealthReport::new(Health::Warn, "node is cordoned");
    }
    HealthReport::ok()
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("node_status", node_status),
    ("node_roles", node_roles),
    ("node_taints", node_taints),
    ("node_internal_ip", node_internal_ip),
    ("node_external_ip", node_external_ip),
    ("node_pods", node_pods),
    ("node_cpu_allocatable", node_cpu_alloc),
    ("node_mem_allocatable", node_mem_alloc),
    ("node_cpu_pct", node_cpu_pct),
    ("node_mem_pct", node_mem_pct),
    ("node_ephemeral_allocatable", node_ephemeral_alloc),
    ("node_gpu_allocatable", node_gpu_alloc),
    ("node_gpu_capacity", node_gpu_cap),
    ("node_gpu_shared_allocatable", node_gpu_shared_alloc),
    ("node_gpu_shared_capacity", node_gpu_shared_cap),
];

pub(super) const HEALTH_FNS: &[(&str, HealthFn)] = &[("node_health", node_health)];
