//! Modal dialogs, including the column picker.

use k9rs_core::{Action, Key};
use k9rs_tui::{ColumnsDialog, Component, Dialog, DialogEvent, DialogValue};

use super::Root;
use crate::msg::CtlMsg;

/// Dialog token of the column picker, which the controller never sees.
const COLUMNS_TOKEN: u64 = u64::MAX;

impl Root {
    /// `shift-c`: choose the columns of the top table.
    pub(super) fn pick_columns(&mut self) -> Vec<Action> {
        let Some(columns) = self.shell.column_choices() else {
            return vec![Action::Status("no columns to choose here".into())];
        };
        let mut dialog = ColumnsDialog::new(columns);
        dialog.set_theme(&self.theme);
        self.modals.push_back((COLUMNS_TOKEN, Box::new(dialog)));
        vec![Action::Render]
    }

    fn choose_columns(&mut self, layout: Option<k9rs_config::state::ColumnLayout>) {
        self.shell.set_column_layout(layout.clone());
        if let Some(gvr) = self.top_gvr() {
            let resource = gvr.resource.clone();
            let _ = self.ctl.send(CtlMsg::SaveColumns { resource, layout });
        }
    }

    pub(super) fn dialog_key(&mut self, k: Key) -> Vec<Action> {
        let Some((token, dialog)) = self.modals.front_mut() else {
            return Vec::new();
        };
        let token = *token;
        let value = match dialog.handle_key(&k) {
            DialogEvent::Pending => return vec![Action::Render],
            DialogEvent::Cancel => None,
            DialogEvent::Submit(v) => Some(v),
        };
        self.modals.pop_front();
        // The column picker is the UI's own; only the choice is saved.
        if token == COLUMNS_TOKEN {
            if let Some(DialogValue::Columns(layout)) = value {
                self.choose_columns(layout);
            }
            return vec![Action::Render];
        }
        let _ = self.ctl.send(CtlMsg::Dialog { token, value });
        vec![Action::Render]
    }
}
