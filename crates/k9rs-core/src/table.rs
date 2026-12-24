//! Table model: columns, rows and the deltas that keep a view in sync.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::object::ObjectKey;
use crate::value::CellValue;

/// Horizontal alignment of a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    /// Left aligned (text).
    #[default]
    Left,
    /// Right aligned (numbers).
    Right,
    /// Centered.
    Center,
}

/// The [`CellValue`] variant a column holds; drives default sort and alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnKind {
    /// [`CellValue::Text`]
    #[default]
    Text,
    /// [`CellValue::Int`]
    Int,
    /// [`CellValue::Quantity`]
    Quantity,
    /// [`CellValue::Timestamp`]
    Timestamp,
    /// [`CellValue::Duration`]
    Duration,
    /// [`CellValue::Percent`]
    Percent,
    /// [`CellValue::Bool`]
    Bool,
    /// [`CellValue::Cpu`]: a CPU quantity shown as whole millicores (k9s style).
    Cpu,
    /// [`CellValue::Memory`]: a memory quantity shown as whole MiB (k9s style).
    Memory,
}

/// Static description of one column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSpec {
    /// Header text, upper case by convention (`NAME`, `READY`).
    pub name: String,
    /// Only shown in "wide" mode.
    pub wide: bool,
    /// Alignment.
    pub align: Align,
    /// Value type.
    pub kind: ColumnKind,
}

impl ColumnSpec {
    /// A visible text column, left aligned.
    pub fn text(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            wide: false,
            align: Align::Left,
            kind: ColumnKind::Text,
        }
    }
}

/// Coarse health used for row colouring and pulses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Health {
    /// Healthy.
    Ok,
    /// Degraded or transitional.
    Warn,
    /// Failing.
    Error,
    /// Finished successfully (Jobs, Succeeded pods).
    Completed,
    /// No opinion.
    #[default]
    Unknown,
}

/// One table row.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Identity; also the row's key in the view.
    pub key: ObjectKey,
    /// One value per [`ColumnSpec`], in column order.
    pub cells: Vec<CellValue>,
    /// Health for colouring.
    pub health: Health,
    /// Object labels, for label-selector filtering.
    pub labels: Labels,
}

/// The labels of a [`Row`]. Shared, because the objects of one workload have
/// the same ones.
pub type Labels = Arc<BTreeMap<String, String>>;

/// Incremental change to a table. A view applies these in order. Rows are
/// shared, so a delta (and a view keeping its rows) copies none of them.
#[derive(Debug, Clone, PartialEq)]
pub enum Delta {
    /// Replace all rows (initial list, resync, or after reconnect).
    Reset(Vec<Arc<Row>>),
    /// Insert or replace rows by key.
    Upsert(Vec<Arc<Row>>),
    /// Remove rows by key.
    Delete(Vec<ObjectKey>),
}

impl Delta {
    /// A [`Delta::Reset`] with these rows.
    pub fn reset(rows: impl IntoIterator<Item = Row>) -> Self {
        Self::Reset(rows.into_iter().map(Arc::new).collect())
    }

    /// A [`Delta::Upsert`] of these rows.
    pub fn upsert(rows: impl IntoIterator<Item = Row>) -> Self {
        Self::Upsert(rows.into_iter().map(Arc::new).collect())
    }
}

/// Sort rows by the typed value in column `col` (ascending, or descending when
/// `desc`), with a stable tiebreak on `(namespace, name)` that is always
/// ascending. [`CellValue::Missing`] (and out-of-range columns) sort last in
/// both directions.
pub fn sort_rows(rows: &mut [Row], col: usize, desc: bool) {
    rows.sort_by(|a, b| cmp_rows(a, b, col, desc));
}

fn cmp_rows(a: &Row, b: &Row, col: usize, desc: bool) -> Ordering {
    let missing = CellValue::Missing;
    let (x, y) = (
        a.cells.get(col).unwrap_or(&missing),
        b.cells.get(col).unwrap_or(&missing),
    );
    let by_value = match (x, y) {
        (CellValue::Missing, CellValue::Missing) => Ordering::Equal,
        (CellValue::Missing, _) => Ordering::Greater,
        (_, CellValue::Missing) => Ordering::Less,
        _ if desc => y.sort_cmp(x),
        _ => x.sort_cmp(y),
    };
    by_value
        .then_with(|| a.key.namespace.cmp(&b.key.namespace))
        .then_with(|| a.key.name.cmp(&b.key.name))
}

impl Row {
    /// Compare two rows as [`sort_rows`] would.
    pub fn sort_cmp(&self, other: &Self, col: usize, desc: bool) -> Ordering {
        cmp_rows(self, other, col, desc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gvr::Gvr;

    fn row(ns: Option<&str>, name: &str, cell: CellValue) -> Row {
        Row {
            key: ObjectKey::new(Gvr::pods(), ns.map(str::to_owned), name),
            cells: vec![cell],
            health: Health::Ok,
            labels: Labels::default(),
        }
    }

    fn names(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.key.name.as_str()).collect()
    }

    #[test]
    fn sort_asc_desc_missing_last_and_tiebreak() {
        let mut rows = vec![
            row(Some("b"), "x", CellValue::Int(2)),
            row(Some("a"), "z", CellValue::Missing),
            row(Some("b"), "a", CellValue::Int(1)),
            row(Some("a"), "y", CellValue::Int(2)),
        ];
        sort_rows(&mut rows, 0, false);
        assert_eq!(names(&rows), ["a", "y", "x", "z"]);
        sort_rows(&mut rows, 0, true);
        assert_eq!(names(&rows), ["y", "x", "a", "z"]); // tiebreak stays ascending
        sort_rows(&mut rows, 9, false); // out of range: all missing -> by key
        assert_eq!(names(&rows), ["y", "z", "a", "x"]);
    }

    #[test]
    fn defaults() {
        assert_eq!(Health::default(), Health::Unknown);
        let c = ColumnSpec::text("NAME");
        assert!(!c.wide);
        assert_eq!(c.kind, ColumnKind::Text);
    }
}
