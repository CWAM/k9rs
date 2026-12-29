//! Taking in data and recomputing the rows, inline or in the background.

use std::collections::HashMap;

use k9rs_core::{Delta, ObjectKey};

use crate::row_index::Spec;

use super::TableView;
use super::render::View;

impl TableView {
    /// Is a background filter/sort job in flight?
    pub fn is_busy(&self) -> bool {
        self.jobs.is_pending()
    }

    fn spec(&self) -> Spec {
        let (column, desc) = self.sort_key();
        Spec {
            column,
            desc,
            filter: self.filter.clone(),
            hidden_status: self.hidden_status(),
            faults_only: self.faults_only,
            now: self.now,
        }
    }

    /// Recompute after the user changed the sort, the filter or the columns.
    pub(super) fn rebuild(&mut self, relayout: bool) {
        self.recompute(relayout, self.interactive_threshold);
    }

    /// Recompute the filtered and sorted rows. Up to `inline_limit` rows this
    /// happens here; above it a latest-wins job runs and the old rows stay on
    /// screen until it lands (see [`Self::poll_jobs`]).
    fn recompute(&mut self, relayout: bool, inline_limit: usize) {
        let selected = self.cursor_anchor();
        let large = self.index.total() > inline_limit;
        let task = self.index.task(self.spec(), large);
        if large {
            self.pending_relayout |= relayout;
            self.jobs.submit(move || task.run());
        } else {
            self.jobs.cancel();
            self.index.install(task.run());
            self.settle(selected, relayout);
        }
    }

    /// Take a finished background result, if any. Returns whether the view changed.
    pub(super) fn poll_jobs(&mut self) -> bool {
        let Some(computed) = self.jobs.poll() else {
            return false;
        };
        let selected = self.cursor_anchor();
        let outdated = self.index.install(computed);
        let relayout = std::mem::take(&mut self.pending_relayout);
        self.settle(selected, relayout);
        if outdated {
            // Bulk changes arrived while computing: show this result, go again.
            self.recompute(relayout, self.async_threshold);
        }
        true
    }

    /// After the rows changed: keep the cursor on the same object if it
    /// survived, else at the same index clamped into range.
    fn settle(&mut self, (key, at): (Option<ObjectKey>, usize), relayout: bool) {
        let pos = key.and_then(|k| self.index.position(&k));
        self.state.select(pos.unwrap_or(at), self.index.len());
        let wanted = self.pending_selection.as_ref().and_then(|(ns, name)| {
            self.index
                .rows()
                .position(|r| r.key.namespace == *ns && r.key.name == *name)
        });
        if let Some(i) = wanted {
            self.state.select(i, self.index.len());
            self.pending_selection = None;
        }
        self.mark_anchor = None;
        if relayout {
            self.relayout();
        }
    }

    pub(super) fn apply_delta(&mut self, delta: &Delta) {
        let selected = self.cursor_anchor();
        // With nothing on screen there is nothing to keep showing meanwhile.
        let empty = self.index.total() == 0;
        let gone: Vec<&ObjectKey> = match delta {
            Delta::Delete(keys) => keys.iter().collect(),
            _ => Vec::new(),
        };
        let applied = self.index.apply(delta, self.jobs.is_pending());
        for k in gone {
            self.marks.remove(k);
        }
        if matches!(delta, Delta::Reset(_)) {
            self.marks.retain(|k| self.index.contains(k));
        }
        match applied {
            crate::row_index::Applied::InPlace => self.settle(selected, true),
            crate::row_index::Applied::Rebuild => {
                let limit = if empty {
                    self.interactive_threshold
                } else {
                    self.async_threshold
                };
                self.recompute(true, limit);
            }
            crate::row_index::Applied::Deferred => self.pending_relayout = true,
        }
    }

    pub(super) fn relayout(&mut self) {
        let empty = HashMap::new();
        let view = View {
            shown: &self.index,
            marks: &self.marks,
            highlights: &empty,
        };
        self.state.relayout(&self.columns, &view, self.now);
    }
}
