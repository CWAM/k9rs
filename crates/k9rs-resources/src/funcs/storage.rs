//! Storage and config kinds: PV, PVC, StorageClass, ConfigMap, Secret.
//!
//! Ported to Rust, with changes, from k9s (<https://github.com/derailed/k9s>, commit
//! 8aff312), `internal/render/{pv,pvc,sc,cm,secret}.go`.
//! Copyright Authors of K9s, Apache-2.0. See `NOTICE` in this crate.

use k9rs_core::{CellValue, Health, Quantity};
use serde_json::Value;

use super::util::{arr_at, bool_at, is_deleting, str_at, text};
use super::{CellFn, Ctx, HealthFn, HealthReport};

const BETA_CLASS: &str = "/metadata/annotations/volume.beta.kubernetes.io~1storage-class";

fn access_modes_str(modes: &[Value]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for m in modes.iter().filter_map(Value::as_str) {
        let abbr = match m {
            "ReadWriteOnce" => "RWO",
            "ReadOnlyMany" => "ROX",
            "ReadWriteMany" => "RWX",
            "ReadWriteOncePod" => "RWOP",
            _ => continue,
        };
        if !seen.contains(&abbr) {
            seen.push(abbr);
        }
    }
    seen.join(",")
}

fn pv_access_modes(c: &Ctx<'_>) -> CellValue {
    text(access_modes_str(arr_at(c.obj, "/spec/accessModes")))
}

fn pvc_access_modes(c: &Ctx<'_>) -> CellValue {
    if str_at(c.obj, "/spec/volumeName").is_empty() {
        return text("");
    }
    text(access_modes_str(arr_at(c.obj, "/status/accessModes")))
}

fn pvc_capacity(c: &Ctx<'_>) -> CellValue {
    if str_at(c.obj, "/spec/volumeName").is_empty() {
        return CellValue::Missing;
    }
    c.obj
        .pointer("/status/capacity/storage")
        .and_then(Value::as_str)
        .and_then(|s| Quantity::parse(s).ok())
        .map_or(CellValue::Missing, CellValue::Quantity)
}

fn class_of(obj: &Value) -> String {
    let beta = str_at(obj, BETA_CLASS);
    if beta.is_empty() {
        str_at(obj, "/spec/storageClassName").to_owned()
    } else {
        beta.to_owned()
    }
}

fn storage_class(c: &Ctx<'_>) -> CellValue {
    text(class_of(c.obj))
}

fn pv_claim(c: &Ctx<'_>) -> CellValue {
    let (ns, n) = (
        str_at(c.obj, "/spec/claimRef/namespace"),
        str_at(c.obj, "/spec/claimRef/name"),
    );
    text(match (ns.is_empty(), n.is_empty()) {
        (_, true) => String::new(),
        (true, false) => n.to_owned(),
        _ => format!("{ns}/{n}"),
    })
}

fn pv_volume_mode(c: &Ctx<'_>) -> CellValue {
    let m = str_at(c.obj, "/spec/volumeMode");
    text(if m.is_empty() { "<none>" } else { m })
}

/// `status.phase`, or `Terminating` once the object is being deleted.
fn phase(c: &Ctx<'_>) -> CellValue {
    text(if is_deleting(c.obj) {
        "Terminating"
    } else {
        str_at(c.obj, "/status/phase")
    })
}

fn sc_name(c: &Ctx<'_>) -> CellValue {
    let is_default = [
        "storageclass.kubernetes.io/is-default-class",
        "storageclass.beta.kubernetes.io/is-default-class",
    ]
    .iter()
    .any(|k| {
        c.obj
            .pointer("/metadata/annotations")
            .and_then(|a| a.get(*k))
            .and_then(Value::as_str)
            == Some("true")
    });
    let n = str_at(c.obj, "/metadata/name");
    text(if is_default {
        format!("{n} (default)")
    } else {
        n.to_owned()
    })
}

fn sc_allow_expansion(c: &Ctx<'_>) -> CellValue {
    CellValue::Bool(bool_at(c.obj, "/allowVolumeExpansion"))
}

/// Number of keys in `.data` (ConfigMap, Secret).
fn data_count(c: &Ctx<'_>) -> CellValue {
    let n = c
        .obj
        .get("data")
        .and_then(Value::as_object)
        .map_or(0, serde_json::Map::len);
    CellValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

fn pvc_health(c: &Ctx<'_>) -> HealthReport {
    let CellValue::Text(p) = phase(c) else {
        return HealthReport::ok();
    };
    match p.as_str() {
        "Bound" | "Available" => HealthReport::ok(),
        "Pending" | "Terminating" => {
            HealthReport::new(Health::Warn, format!("unexpected status {p}"))
        }
        _ => HealthReport::new(Health::Error, format!("unexpected status {p}")),
    }
}

fn pv_health(c: &Ctx<'_>) -> HealthReport {
    let CellValue::Text(p) = phase(c) else {
        return HealthReport::ok();
    };
    match p.as_str() {
        "Failed" => HealthReport::new(Health::Error, "failed to delete or recycle"),
        "Pending" | "Terminating" => HealthReport::new(Health::Warn, ""),
        _ => HealthReport::ok(),
    }
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("pv_access_modes", pv_access_modes),
    ("pvc_access_modes", pvc_access_modes),
    ("pvc_capacity", pvc_capacity),
    ("storage_class", storage_class),
    ("pv_claim", pv_claim),
    ("pv_volume_mode", pv_volume_mode),
    ("phase", phase),
    ("sc_name", sc_name),
    ("sc_allow_expansion", sc_allow_expansion),
    ("data_count", data_count),
];

pub(super) const HEALTH_FNS: &[(&str, HealthFn)] =
    &[("pvc_health", pvc_health), ("pv_health", pv_health)];
