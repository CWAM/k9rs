//! Table model: columns, rows and the deltas that keep a view in sync.

use std::collections::BTreeMap;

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
    pub labels: BTreeMap<String, String>,
}

/// Incremental change to a table. A view applies these in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Delta {
    /// Replace all rows (initial list, resync, or after reconnect).
    Reset(Vec<Row>),
    /// Insert or replace rows by key.
    Upsert(Vec<Row>),
    /// Remove rows by key.
    Delete(Vec<ObjectKey>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        assert_eq!(Health::default(), Health::Unknown);
        let c = ColumnSpec::text("NAME");
        assert!(!c.wide);
        assert_eq!(c.kind, ColumnKind::Text);
    }
}
