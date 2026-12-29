//! The sort column and direction.

use std::sync::PoisonError;

use k9rs_core::Action;

use crate::widgets::{SortDir, SortIndicator};

use super::TableView;

impl TableView {
    pub(super) fn publish_sort(&self) {
        let Some(probe) = &self.sort_probe else {
            return;
        };
        let sort = self.sort.and_then(|s| {
            let column = self.columns.get(s.column)?;
            Some((column.name.clone(), s.dir == SortDir::Desc))
        });
        if sort.is_some() {
            *probe.lock().unwrap_or_else(PoisonError::into_inner) = sort;
        }
    }

    /// Current sort column and direction.
    pub fn sort(&self) -> Option<(usize, SortDir)> {
        self.sort.map(|s| (s.column, s.dir))
    }

    pub(super) fn sort_key(&self) -> (usize, bool) {
        self.sort.map_or((self.name_column(), false), |s| {
            (s.column, s.dir == SortDir::Desc)
        })
    }

    pub(super) fn set_sort_column(&mut self, name: &str) -> Vec<Action> {
        let Some(col) = self.column_named(name) else {
            return vec![Action::Status(format!("no {name} column"))];
        };
        self.sort_by_column(col)
    }

    /// Sort by column `col`: ascending, or flipped when it is already the sort
    /// column (k9s `SortSelectedColumn`). The cursor moves onto that column.
    pub(super) fn sort_by_column(&mut self, col: usize) -> Vec<Action> {
        if col >= self.columns.len() {
            return Vec::new();
        }
        let dir = match self.sort {
            Some(s) if s.column == col => s.dir.flip(),
            _ => SortDir::Asc,
        };
        self.sort = Some(SortIndicator { column: col, dir });
        self.selected_column = col;
        self.publish_sort();
        self.rebuild(false);
        Vec::new()
    }
}
