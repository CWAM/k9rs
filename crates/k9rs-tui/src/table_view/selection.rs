//! The cursor, the marked rows and reading them.

use std::collections::HashSet;

use k9rs_core::{Gvr, ObjectKey, Row};

use super::TableView;

impl TableView {
    /// The resource this view shows.
    pub fn gvr(&self) -> &Gvr {
        &self.gvr
    }

    /// Number of rows after filtering.
    pub fn visible_len(&self) -> usize {
        self.index.len()
    }

    /// Index of the cursor in the visible rows.
    pub fn cursor(&self) -> usize {
        self.state.selected()
    }

    /// The row under the cursor.
    pub fn selected(&self) -> Option<&Row> {
        self.index.row(self.state.selected())
    }

    /// Key of the row under the cursor.
    pub fn selected_key(&self) -> Option<&ObjectKey> {
        self.selected().map(|r| &r.key)
    }

    /// Marked rows that are currently visible, in display order.
    pub fn marked_keys(&self) -> Vec<&ObjectKey> {
        if self.marks.is_empty() {
            return Vec::new();
        }
        self.index
            .rows()
            .map(|r| &r.key)
            .filter(|k| self.marks.contains(*k))
            .collect()
    }

    /// `(column name, displayed text)` of the cursor row, for every column.
    pub fn selected_cells(&self) -> Vec<(String, String)> {
        let Some(row) = self.selected() else {
            return Vec::new();
        };
        self.columns
            .iter()
            .zip(&row.cells)
            .map(|(c, v)| (c.name.clone(), v.display(self.now)))
            .collect()
    }

    /// Marked rows (keys).
    pub fn marked(&self) -> &HashSet<ObjectKey> {
        &self.marks
    }

    /// Names of the visible rows in display order (handy for tests and status).
    pub fn visible_names(&self) -> Vec<&str> {
        self.index.rows().map(|r| r.key.name.as_str()).collect()
    }

    pub(super) fn cursor_anchor(&self) -> (Option<ObjectKey>, usize) {
        let at = self.state.selected();
        (self.selected_key().cloned(), at)
    }

    pub(super) fn toggle_mark(&mut self) {
        let idx = self.state.selected();
        if let Some(k) = self.index.row(idx).map(|r| r.key.clone()) {
            if !self.marks.remove(&k) {
                self.marks.insert(k);
            }
            self.mark_anchor = Some(idx);
        }
    }

    pub(super) fn mark_range(&mut self) {
        let cur = self.state.selected();
        let anchor = self.mark_anchor.unwrap_or(cur);
        let (a, b) = (anchor.min(cur), anchor.max(cur));
        for r in self.index.rows().skip(a).take(b + 1 - a) {
            self.marks.insert(r.key.clone());
        }
        self.mark_anchor = Some(cur);
    }
}
