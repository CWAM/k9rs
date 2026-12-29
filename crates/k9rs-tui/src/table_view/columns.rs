//! Which columns are on screen, and the column cursor.

use k9rs_core::Action;

use super::TableView;

impl TableView {
    /// Work out [`Self::order`] from the layout and the columns there are.
    pub(super) fn apply_layout(&mut self) {
        self.order = self.layout.as_ref().map(|layout| {
            let mut order: Vec<usize> = layout
                .shown
                .iter()
                .filter_map(|n| self.column_named(n))
                .collect();
            let listed = |name: &str| {
                let mut all = layout.shown.iter().chain(&layout.hidden);
                all.any(|n| n.eq_ignore_ascii_case(name))
            };
            // Columns the layout does not know keep their default.
            order.extend(
                (0..self.columns.len())
                    .filter(|&i| !self.columns[i].wide && !listed(&self.columns[i].name)),
            );
            if order.is_empty() && !self.columns.is_empty() {
                order.push(self.name_column());
            }
            order
        });
    }

    /// Whether wide columns are shown.
    pub fn is_wide(&self) -> bool {
        self.wide
    }

    pub(super) fn name_column(&self) -> usize {
        self.column_named("NAME").unwrap_or(0)
    }

    pub(super) fn column_named(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// Indices of the columns on screen: wide columns only in wide mode.
    pub(super) fn visible_columns(&self) -> Vec<usize> {
        if let Some(order) = &self.order {
            return order.clone();
        }
        self.columns
            .iter()
            .enumerate()
            .filter(|(_, c)| self.wide || !c.wide)
            .map(|(i, _)| i)
            .collect()
    }

    /// Keep the column cursor on a visible column: the current one if still
    /// shown, else the sort column, else NAME, else the first visible one.
    pub(super) fn fix_selected_column(&mut self) {
        let visible = self.visible_columns();
        if visible.contains(&self.selected_column) {
            return;
        }
        let candidates = [self.sort.map(|s| s.column), Some(self.name_column())];
        self.selected_column = candidates
            .into_iter()
            .flatten()
            .find(|c| visible.contains(c))
            .or_else(|| visible.first().copied())
            .unwrap_or(0);
    }

    /// Move the column cursor to the previous or next visible column, wrapping
    /// at either end (k9s `SelectPrevColumn`/`SelectNextColumn`).
    pub(super) fn move_selected_column(&mut self, step: isize) -> Vec<Action> {
        let visible = self.visible_columns();
        let Some(pos) = visible.iter().position(|&c| c == self.selected_column) else {
            self.fix_selected_column();
            return Vec::new();
        };
        let len = isize::try_from(visible.len()).unwrap_or(isize::MAX);
        let next = isize::try_from(pos).unwrap_or(0) + step;
        let idx = usize::try_from(next.rem_euclid(len)).unwrap_or(0);
        self.selected_column = visible[idx];
        let name = self.columns[self.selected_column].name.clone();
        vec![Action::Status(format!("column {name}"))]
    }
}
