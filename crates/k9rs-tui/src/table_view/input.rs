//! What keys do.

use k9rs_core::{Action, Key};

use crate::keymap::{Lookup, ids};

use super::TableView;

impl TableView {
    pub(super) fn do_action(&mut self, id: &str) -> Vec<Action> {
        let len = self.index.len();
        let page = isize::try_from(self.state.page_size()).unwrap_or(isize::MAX);
        match id {
            ids::UP => self.state.move_by(-1, len),
            ids::DOWN => self.state.move_by(1, len),
            ids::TOP => self.state.select(0, len),
            ids::BOTTOM => self.state.select(len.saturating_sub(1), len),
            ids::PAGE_UP => self.state.move_by(-page, len),
            ids::PAGE_DOWN => self.state.move_by(page, len),
            ids::HALF_UP => self.state.move_by(-(page / 2).max(1), len),
            ids::HALF_DOWN => self.state.move_by((page / 2).max(1), len),
            ids::MARK => self.toggle_mark(),
            ids::MARK_RANGE => self.mark_range(),
            ids::MARK_CLEAR => {
                self.marks.clear();
                self.mark_anchor = None;
            }
            ids::TOGGLE_WIDE => {
                self.wide = !self.wide;
                self.fix_selected_column();
            }
            ids::HIDE_COMPLETED if self.gvr.resource == "pods" => {
                self.hide_completed = !self.hide_completed;
                if let Some(f) = &self.on_hide_completed {
                    f(self.hide_completed);
                }
                self.rebuild(false);
            }
            ids::FAULTS => {
                self.faults_only = !self.faults_only;
                self.rebuild(false);
            }
            ids::SORT_NAME => return self.set_sort_column("NAME"),
            ids::SORT_AGE => return self.set_sort_column("AGE"),
            ids::SORT_STATUS => return self.set_sort_column("STATUS"),
            ids::SORT_SELECTED => return self.sort_by_column(self.selected_column),
            ids::COLUMN_PREV => return self.move_selected_column(-1),
            ids::COLUMN_NEXT => return self.move_selected_column(1),
            ids::ENTER => {
                return self
                    .selected_key()
                    .map_or_else(Vec::new, |k| vec![Action::Select(k.clone())]);
            }
            _ => return Vec::new(),
        }
        vec![Action::Render]
    }

    pub(super) fn on_key(&mut self, key: Key) -> Vec<Action> {
        match self.matcher.feed(&self.keymap, key) {
            Lookup::Action(id) => {
                // The user is driving now: do not move the cursor later.
                self.pending_selection = None;
                self.do_action(&id)
            }
            Lookup::Pending => Vec::new(),
            // Not ours: pass it up so the application can look it up in the
            // action table (delete, scale, plugins, ...).
            Lookup::None => vec![Action::Key(key)],
        }
    }
}
