//! Functions shared by many kinds.

use k9rs_core::CellValue;

use super::util::{container_field, map_to_str, selector_str, text};
use super::{CellFn, Ctx, ts};

/// `AGE`: creation time as a timestamp (rendered as an age by the UI).
fn age(c: &Ctx<'_>) -> CellValue {
    ts(c.obj.pointer("/metadata/creationTimestamp"))
        .map_or(CellValue::Missing, CellValue::Timestamp)
}

/// `LABELS`: `k=v,k=v` sorted.
fn labels(c: &Ctx<'_>) -> CellValue {
    text(map_to_str(c.obj.pointer("/metadata/labels")))
}

/// `VALID`: the health message already computed for the row.
fn valid(c: &Ctx<'_>) -> CellValue {
    text(c.health.message.clone())
}

/// Port-forward marker column; filled in by the UI overlay.
// TODO(phase-3): the TUI overlays "●" for active port-forwards.
fn port_forward(_: &Ctx<'_>) -> CellValue {
    CellValue::Missing
}

/// `SELECTOR` of a workload/service (label selector or flat map).
fn selector(c: &Ctx<'_>) -> CellValue {
    let v = ["/spec/selector", "/spec/jobTemplate/spec/selector"]
        .iter()
        .find_map(|p| c.obj.pointer(p));
    v.map_or(CellValue::Missing, |s| text(selector_str(s)))
}

/// Container names of a workload's pod template, `,`-joined.
fn containers(c: &Ctx<'_>) -> CellValue {
    text(container_field(c.obj, "name").join(","))
}

/// Container images of a workload's pod template, `,`-joined.
fn images(c: &Ctx<'_>) -> CellValue {
    text(container_field(c.obj, "image").join(","))
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("age", age),
    ("labels", labels),
    ("valid", valid),
    ("port_forward", port_forward),
    ("selector", selector),
    ("containers", containers),
    ("images", images),
];
