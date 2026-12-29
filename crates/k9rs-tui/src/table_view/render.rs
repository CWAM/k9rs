//! Feeding the table widget: the rows and their filter highlights.

use std::collections::{HashMap, HashSet};

use k9rs_core::ObjectKey;

use crate::row_index::Index;
use crate::widgets::{CellHighlight, RowRef, RowSource};

use super::TableView;

pub(super) struct View<'a> {
    pub(super) shown: &'a Index,
    pub(super) marks: &'a HashSet<ObjectKey>,
    pub(super) highlights: &'a HashMap<usize, Vec<CellHighlight>>,
}

impl RowSource for View<'_> {
    fn len(&self) -> usize {
        self.shown.len()
    }
    fn get(&self, i: usize) -> Option<RowRef<'_>> {
        let row = self.shown.row(i)?;
        Some(RowRef {
            row,
            marked: !self.marks.is_empty() && self.marks.contains(&row.key),
            highlights: self.highlights.get(&i).map_or(&[], Vec::as_slice),
        })
    }
}

impl TableView {
    #[cfg(test)]
    pub(super) fn window_highlights_for_test(&self) -> HashMap<usize, Vec<CellHighlight>> {
        self.window_highlights()
    }

    /// Highlights for the rows in the viewport.
    ///
    /// The filter matches the row's *joined* text (cells separated by one space),
    /// so regexes and fuzzy patterns can span cells. Each returned byte range is
    /// then split back into per-cell [`CellHighlight`]s; a range that covers a
    /// separator simply skips it. Label-only and inverse filters highlight nothing.
    pub(super) fn window_highlights(&self) -> HashMap<usize, Vec<CellHighlight>> {
        let mut out = HashMap::new();
        if self.filter.is_empty() {
            return out;
        }
        let end = (self.state.offset() + self.state.page_size()).min(self.index.len());
        for i in self.state.offset()..end {
            let Some(row) = self.index.row(i) else {
                continue;
            };
            let cells: Vec<String> = row.cells.iter().map(|c| c.display(self.now)).collect();
            let joined = cells.join(" ");
            let Some(m) = self.filter.matches_row(&joined, &row.labels) else {
                continue;
            };
            let mut hl = Vec::new();
            let mut start = 0usize;
            for (column, cell) in cells.iter().enumerate() {
                let end = start + cell.len();
                for r in &m.ranges {
                    let (a, b) = (r.start.max(start), r.end.min(end));
                    if a < b {
                        hl.push(CellHighlight {
                            column,
                            range: a - start..b - start,
                        });
                    }
                }
                start = end + 1;
            }
            if !hl.is_empty() {
                out.insert(i, hl);
            }
        }
        out
    }
}
