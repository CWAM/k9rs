//! What the command palette offers and what choosing an entry does. The list
//! widget itself is [`k9rs_tui::palette`].

use crate::history::Location;
use k9rs_core::Key;
use k9rs_tui::palette::PaletteItem;
use k9rs_tui::{KeyHint, KeySpec};

/// Items remembered for ranking.
const RECENT: usize = 20;

/// What a palette entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// Execute a `:command`.
    Command(String),
    /// Press a key in the current view (actions and plugins).
    Key(Key),
    /// Open the `:` prompt with this typed: the command needs arguments.
    Prompt(String),
    /// Jump to a history entry.
    History(Box<Location>),
}

/// The entries of one palette, built by the controller.
#[derive(Debug, Default)]
pub struct Palette {
    items: Vec<PaletteItem>,
    runs: Vec<Run>,
}

impl Palette {
    /// Add one entry; `recent` decides its rank.
    pub fn add(
        &mut self,
        recent: &Recent,
        group: &'static str,
        label: impl Into<String>,
        detail: impl Into<String>,
        key: impl Into<String>,
        run: Run,
    ) {
        let recency = recent.position(&run);
        self.items.push(PaletteItem {
            group,
            label: label.into(),
            detail: detail.into(),
            key: key.into(),
            recency,
            denied: false,
        });
        self.runs.push(run);
    }

    /// Add the actions and plugins of the footer `hints` of the current view.
    pub fn add_actions(&mut self, recent: &Recent, hints: &[KeyHint]) {
        for h in hints {
            let Some(key) = hint_key(&h.key) else {
                continue;
            };
            if !self.runs.contains(&Run::Key(key)) {
                let (desc, shown) = (h.desc.clone(), h.key.clone());
                let why = if h.denied { "not allowed" } else { "" };
                self.add(recent, "action", desc, why, shown, Run::Key(key));
                if let Some(item) = self.items.last_mut() {
                    item.denied = h.denied;
                }
            }
        }
    }

    /// The entries for the widget and what each does.
    pub fn split(self) -> (Vec<PaletteItem>, Vec<Run>) {
        (self.items, self.runs)
    }
}

/// The key of a `<ctrl-d>` footer hint.
fn hint_key(shown: &str) -> Option<Key> {
    let inner = shown.strip_prefix('<')?.strip_suffix('>')?;
    let spec: KeySpec = inner.parse().ok()?;
    match spec.keys() {
        [k] => Some(*k),
        _ => None,
    }
}

/// Recently used entries, latest first (this session only).
#[derive(Debug, Default)]
pub struct Recent(Vec<Run>);

impl Recent {
    /// Note that `run` was used.
    pub fn used(&mut self, run: Run) {
        self.0.retain(|r| *r != run);
        self.0.insert(0, run);
        self.0.truncate(RECENT);
    }

    fn position(&self, run: &Run) -> Option<usize> {
        self.0.iter().position(|r| r == run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_replay_their_key_and_recent_ones_are_marked() {
        let mut recent = Recent::default();
        let key = hint_key("<ctrl-d>").expect("key");
        assert_eq!(key, Key::ctrl('d'));
        recent.used(Run::Key(key));
        let mut p = Palette::default();
        p.add_actions(
            &recent,
            &[KeyHint::new("ctrl-d", "Delete"), KeyHint::new("g g", "top")],
        );
        let (items, runs) = p.split();
        assert_eq!(runs, [Run::Key(key)]);
        assert_eq!(
            (items[0].recency, items[0].key.as_str()),
            (Some(0), "<ctrl-d>")
        );
    }
}
