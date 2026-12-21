//! Table model: columns, rows and the deltas that keep a view in sync.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use indexmap::IndexMap;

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

impl Delta {
    /// Apply this delta to a plain row vector (order of surviving rows is kept;
    /// upserts replace in place, new rows are appended). For large or hot sets
    /// prefer [`RowStore`].
    pub fn apply(&self, rows: &mut Vec<Row>) {
        match self {
            Self::Reset(new) => rows.clone_from(new),
            Self::Upsert(new) => {
                let mut index: HashMap<ObjectKey, usize> = rows
                    .iter()
                    .enumerate()
                    .map(|(i, r)| (r.key.clone(), i))
                    .collect();
                for r in new {
                    if let Some(&i) = index.get(&r.key) {
                        rows[i] = r.clone();
                    } else {
                        index.insert(r.key.clone(), rows.len());
                        rows.push(r.clone());
                    }
                }
            }
            Self::Delete(keys) => {
                let gone: HashSet<&ObjectKey> = keys.iter().collect();
                rows.retain(|r| !gone.contains(&r.key));
            }
        }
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

/// The single owner of "a view's current rows": O(1) upsert/delete by
/// [`ObjectKey`], applies [`Delta`]s. Iteration order is insertion order until a
/// delete (which swaps the last row into the hole); sort for display with
/// [`RowStore::sorted`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RowStore {
    rows: IndexMap<ObjectKey, Row>,
}

impl RowStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a delta. `Reset` replaces everything.
    pub fn apply(&mut self, delta: Delta) {
        match delta {
            Delta::Reset(rows) => {
                self.rows.clear();
                self.upsert_all(rows);
            }
            Delta::Upsert(rows) => self.upsert_all(rows),
            Delta::Delete(keys) => {
                for k in &keys {
                    self.remove(k);
                }
            }
        }
    }

    fn upsert_all(&mut self, rows: Vec<Row>) {
        for r in rows {
            self.upsert(r);
        }
    }

    /// Insert or replace a row; returns the previous row with that key.
    pub fn upsert(&mut self, row: Row) -> Option<Row> {
        self.rows.insert(row.key.clone(), row)
    }

    /// Remove a row by key.
    pub fn remove(&mut self, key: &ObjectKey) -> Option<Row> {
        self.rows.swap_remove(key)
    }

    /// Look up a row.
    pub fn get(&self, key: &ObjectKey) -> Option<&Row> {
        self.rows.get(key)
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// `true` if there are no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Rows in store order.
    pub fn iter(&self) -> impl Iterator<Item = &Row> {
        self.rows.values()
    }

    /// References to the rows sorted like [`sort_rows`].
    pub fn sorted(&self, col: usize, desc: bool) -> Vec<&Row> {
        let mut v: Vec<&Row> = self.rows.values().collect();
        v.sort_by(|a, b| cmp_rows(a, b, col, desc));
        v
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
            labels: BTreeMap::new(),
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
    fn delta_apply_vec() {
        let mut rows = vec![
            row(None, "a", CellValue::Int(1)),
            row(None, "b", CellValue::Int(1)),
        ];
        Delta::Upsert(vec![
            row(None, "b", CellValue::Int(9)),
            row(None, "c", CellValue::Int(3)),
        ])
        .apply(&mut rows);
        assert_eq!(names(&rows), ["a", "b", "c"]);
        assert_eq!(rows[1].cells[0], CellValue::Int(9));
        Delta::Delete(vec![rows[0].key.clone()]).apply(&mut rows);
        assert_eq!(names(&rows), ["b", "c"]);
        Delta::Reset(vec![row(None, "z", CellValue::Missing)]).apply(&mut rows);
        assert_eq!(names(&rows), ["z"]);
    }

    #[test]
    fn row_store_matches_vec_semantics() {
        let mut s = RowStore::new();
        s.apply(Delta::Reset(vec![
            row(None, "a", CellValue::Int(3)),
            row(None, "b", CellValue::Int(1)),
        ]));
        assert_eq!(s.len(), 2);
        s.apply(Delta::Upsert(vec![
            row(None, "a", CellValue::Int(0)),
            row(None, "c", CellValue::Int(2)),
        ]));
        assert_eq!(s.len(), 3);
        let order: Vec<_> = s
            .sorted(0, false)
            .iter()
            .map(|r| r.key.name.clone())
            .collect();
        assert_eq!(order, ["a", "b", "c"]);
        let k = ObjectKey::new(Gvr::pods(), None, "b");
        s.apply(Delta::Delete(vec![k.clone(), k.clone()]));
        assert!(s.get(&k).is_none());
        assert_eq!(s.len(), 2);
        assert!(!s.is_empty());
        assert_eq!(s.iter().count(), 2);
    }

    #[test]
    fn defaults() {
        assert_eq!(Health::default(), Health::Unknown);
        let c = ColumnSpec::text("NAME");
        assert!(!c.wide);
        assert_eq!(c.kind, ColumnKind::Text);
    }
}
