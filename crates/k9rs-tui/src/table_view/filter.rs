//! The filter text and what the view hides.

use k9rs_filter::FilterError;

use super::TableView;

impl TableView {
    /// Are completed pods hidden?
    pub fn hides_completed(&self) -> bool {
        self.hide_completed
    }

    pub(super) fn hidden_status(&self) -> Option<usize> {
        self.hide_completed
            .then(|| self.column_named("STATUS"))
            .flatten()
    }

    /// The error from the last `SetFilter`, if its text did not parse. While it
    /// is set the previous valid filter stays in effect.
    pub fn filter_error(&self) -> Option<&FilterError> {
        self.filter_error.as_ref()
    }

    /// Current filter text.
    pub fn filter_text(&self) -> &str {
        &self.filter_text
    }
}
