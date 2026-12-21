//! Table rows for the Helm views (columns mirror k9s' `render/helm`).

use jiff::Timestamp;
use k9rs_core::{CellValue, ColumnKind, ColumnSpec, Gvr, Health, ObjectKey, Row};

use crate::index::{ReleaseMeta, Status};
use crate::release::Release;

/// Placeholder shown where a column needs the (not yet decoded) payload.
pub const PENDING: &str = "-";

/// Synthetic resource id for Helm rows (not a real API resource).
pub fn gvr() -> Gvr {
    Gvr::new("helm.sh", "v3", "releases")
}

/// Columns of the release list.
pub fn release_columns() -> Vec<ColumnSpec> {
    let mut cols = vec![
        ColumnSpec::text("NAMESPACE"),
        ColumnSpec::text("NAME"),
        ColumnSpec::text("REVISION"),
        ColumnSpec::text("STATUS"),
        ColumnSpec::text("CHART"),
        ColumnSpec::text("APP VERSION"),
        ColumnSpec::text("VALID"),
        ColumnSpec::text("AGE"),
    ];
    cols[2].kind = ColumnKind::Int;
    cols[6].wide = true;
    cols[7].kind = ColumnKind::Timestamp;
    cols
}

/// Columns of the history view.
pub fn history_columns() -> Vec<ColumnSpec> {
    let mut cols = vec![
        ColumnSpec::text("REVISION"),
        ColumnSpec::text("STATUS"),
        ColumnSpec::text("CHART"),
        ColumnSpec::text("APP VERSION"),
        ColumnSpec::text("DESCRIPTION"),
        ColumnSpec::text("UPDATED"),
        ColumnSpec::text("VALID"),
    ];
    cols[0].kind = ColumnKind::Int;
    cols[5].kind = ColumnKind::Timestamp;
    cols[6].wide = true;
    cols
}

/// Row colouring for a status.
pub fn health(s: Status) -> Health {
    match s {
        Status::Deployed => Health::Ok,
        Status::Failed => Health::Error,
        Status::PendingInstall
        | Status::PendingUpgrade
        | Status::PendingRollback
        | Status::Uninstalling => Health::Warn,
        Status::Superseded | Status::Uninstalled => Health::Completed,
        Status::Unknown => Health::Unknown,
    }
}

/// The VALID column: empty when `deployed`, else k9s' diagnosis text.
fn valid(s: Status) -> CellValue {
    CellValue::Text(if s == Status::Deployed {
        String::new()
    } else {
        "chart is in an invalid state".to_owned()
    })
}

fn text(s: &str) -> CellValue {
    CellValue::Text(s.to_owned())
}

fn when(rel: Option<&Release>, m: &ReleaseMeta) -> CellValue {
    rel.and_then(|r| r.info.last_deployed)
        .or(m.modified_at)
        .map_or(CellValue::Missing, CellValue::Timestamp)
}

fn chart_cells(rel: Option<&Release>) -> (CellValue, CellValue) {
    match rel {
        Some(r) => (
            CellValue::Text(r.chart.metadata.label()),
            text(&r.chart.metadata.app_version),
        ),
        None => (text(PENDING), text(PENDING)),
    }
}

/// Row for the list view: the latest revision of a release. `rel` is the decoded
/// payload when available; otherwise CHART/APP VERSION show [`PENDING`].
pub fn release_row(m: &ReleaseMeta, rel: Option<&Release>) -> Row {
    let (chart, app) = chart_cells(rel);
    Row {
        key: ObjectKey::new(gvr(), Some(m.id.namespace.clone()), m.id.name.clone()),
        cells: vec![
            text(&m.id.namespace),
            text(&m.id.name),
            CellValue::Int(i64::from(m.revision)),
            text(m.status.as_str()),
            chart,
            app,
            valid(m.status),
            when(rel, m),
        ],
        health: health(m.status),
        labels: std::collections::BTreeMap::default(),
    }
}

/// Row for the history view; the key name is `<release>:<revision>` like k9s.
pub fn history_row(m: &ReleaseMeta, rel: Option<&Release>) -> Row {
    let (chart, app) = chart_cells(rel);
    let desc = rel.map_or(PENDING, |r| r.info.description.as_str());
    Row {
        key: ObjectKey::new(
            gvr(),
            Some(m.id.namespace.clone()),
            format!("{}:{}", m.id.name, m.revision),
        ),
        cells: vec![
            CellValue::Int(i64::from(m.revision)),
            text(m.status.as_str()),
            chart,
            app,
            text(desc),
            when(rel, m),
            valid(m.status),
        ],
        health: health(m.status),
        labels: std::collections::BTreeMap::default(),
    }
}

/// Convenience: timestamp used for AGE, exposed for sorting/tests.
pub fn row_time(m: &ReleaseMeta, rel: Option<&Release>) -> Option<Timestamp> {
    match when(rel, m) {
        CellValue::Timestamp(t) => Some(t),
        _ => None,
    }
}
