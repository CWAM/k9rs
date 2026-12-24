//! Pinned contexts: `:pin`, `:unpin` and `alt-1`…`alt-9`, kept in the state
//! file in the order they were pinned.

use std::path::PathBuf;

use k9rs_config::state::StateFile;
use k9rs_core::Action;

use super::AppController;

/// Contexts that have a key.
pub const MAX_PINNED: usize = 9;

impl AppController {
    /// The pinned contexts, first key first.
    pub(super) fn pinned_contexts(&self) -> Vec<String> {
        let loaded = self.cfg.state_path.as_deref().map(StateFile::load);
        loaded
            .and_then(Result::ok)
            .map(|st| st.pinned_contexts)
            .unwrap_or_default()
    }

    /// `:pin [context]`; without a name, the current context.
    pub(super) fn pin_context(&mut self, name: Option<String>) {
        let Some((name, path)) = self.pin_target(name) else {
            return;
        };
        if self.cfg.kubeconfigs.context(&name).is_none() {
            return self.err(format!("context {name:?} not found"));
        }
        let mut pinned = self.pinned_contexts();
        let slot = if let Some(at) = pinned.iter().position(|p| *p == name) {
            at
        } else if pinned.len() >= MAX_PINNED {
            return self.err("nine contexts are pinned already; :unpin one");
        } else {
            pinned.push(name.clone());
            pinned.len() - 1
        };
        self.save_pinned(&path, pinned, &format!("pinned {name} to alt-{}", slot + 1));
    }

    /// `:unpin [context]`; without a name, the current context.
    pub(super) fn unpin_context(&mut self, name: Option<String>) {
        let Some((name, path)) = self.pin_target(name) else {
            return;
        };
        let mut pinned = self.pinned_contexts();
        let before = pinned.len();
        pinned.retain(|p| *p != name);
        if pinned.len() == before {
            return self.err(format!("context {name:?} is not pinned"));
        }
        self.save_pinned(&path, pinned, &format!("unpinned {name}"));
    }

    /// Switch to the context pinned in `slot` (from 0).
    pub(super) async fn switch_pinned(&mut self, slot: usize) {
        let Some(name) = self.pinned_contexts().into_iter().nth(slot) else {
            return self.act(Action::Status(format!(
                "no context pinned to alt-{}; :pin adds one",
                slot + 1
            )));
        };
        if self.live.as_ref().is_some_and(|l| l.context == name) {
            return self.act(Action::Status(format!("already in {name}")));
        }
        self.switch_context(&name, None).await;
    }

    fn pin_target(&mut self, name: Option<String>) -> Option<(String, PathBuf)> {
        let current = || self.live.as_ref().map(|l| l.context.clone());
        let Some(name) = name.or_else(current) else {
            self.err("not connected: name the context");
            return None;
        };
        let Some(path) = self.cfg.state_path.clone() else {
            self.err("no state file to save pins in");
            return None;
        };
        Some((name, path))
    }

    fn save_pinned(&mut self, path: &std::path::Path, pinned: Vec<String>, done: &str) {
        match StateFile::update(path, |st| st.pinned_contexts = pinned) {
            Ok(()) => self.act(Action::Status(done.to_owned())),
            Err(e) => self.err(format!("cannot save the pins: {e}")),
        }
    }
}
