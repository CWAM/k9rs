//! Favourite namespaces (keys `1`..`9`), kept the way k9s keeps them: a
//! most-recently-added list per context, seeded from `namespace.favorites` of
//! the per-context `config.yaml`.
//!
//! The list the user built up lives in `state.yaml`
//! (`k9rs_config::state::ContextState::favorites`).

use std::path::{Path, PathBuf};

use k9rs_config::state::StateFile;

/// k9s `MaxFavoritesNS`.
pub const MAX: usize = 9;
/// The namespace k9s starts every list with.
const DEFAULT: &str = "default";

/// The favourites of one context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Favorites {
    list: Vec<String>,
    /// `namespace.lockFavorites`: the configured list never changes.
    locked: bool,
    store: Option<(PathBuf, String)>,
}

impl Favorites {
    /// The list of context `key`: what was saved in `state_path`, then
    /// whatever `configured` adds; `default` when there is neither.
    pub fn open(
        state_path: Option<&Path>,
        key: String,
        configured: Vec<String>,
        locked: bool,
    ) -> Self {
        let store = state_path.map(|p| (p.to_owned(), key));
        let mut list = if locked {
            Vec::new()
        } else {
            store
                .as_ref()
                .and_then(|(path, key)| StateFile::load(path).ok()?.contexts.remove(key))
                .map(|c| c.favorites)
                .unwrap_or_default()
        };
        for ns in configured {
            if !list.contains(&ns) {
                list.push(ns);
            }
        }
        if list.is_empty() {
            list.push(DEFAULT.to_owned());
        }
        list.truncate(MAX);
        Self {
            list,
            locked,
            store,
        }
    }

    /// The namespaces of keys `1`..`9`, in key order (`all` is key `0`).
    pub fn keys(&self) -> Vec<String> {
        self.list.iter().filter(|n| *n != "all").cloned().collect()
    }

    /// `ns` was switched to: put it first unless it is already listed (so keys
    /// do not move around), and save.
    pub fn visit(&mut self, ns: &str) {
        if self.locked || ns == "all" || self.list.iter().any(|n| n == ns) {
            return;
        }
        self.list.insert(0, ns.to_owned());
        self.list.truncate(MAX);
        self.save();
    }

    fn save(&self) {
        let Some((path, key)) = &self.store else {
            return;
        };
        let saved = StateFile::update(path, |st| {
            st.contexts
                .entry(key.clone())
                .or_default()
                .favorites
                .clone_from(&self.list);
        });
        if let Err(e) = saved {
            tracing::warn!(error = %e, "cannot save favourite namespaces");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn new_namespaces_go_first_and_known_ones_stay_put() {
        let mut f = Favorites::open(None, "c/x".into(), Vec::new(), false);
        assert_eq!(f.keys(), ["default"]);
        f.visit("demo");
        f.visit("default");
        f.visit("all");
        assert_eq!(f.keys(), ["demo", "default"]);
        for i in 0..20 {
            f.visit(&format!("ns{i}"));
        }
        assert_eq!(f.keys().len(), MAX);
        assert_eq!(f.keys()[0], "ns19");
    }

    #[test]
    fn saved_lists_survive_and_merge_with_the_configured_ones() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.yaml");
        let open =
            |cfg: &[&str], locked| Favorites::open(Some(&state), "c/x".into(), s(cfg), locked);
        open(&["kube-system"], false).visit("demo");
        assert_eq!(open(&[], false).keys(), ["demo", "kube-system"]);
        assert_eq!(
            open(&["prod"], false).keys(),
            ["demo", "kube-system", "prod"]
        );
        // Locked: exactly the configured list, and nothing is added.
        let mut locked = open(&["prod"], true);
        locked.visit("other");
        assert_eq!(locked.keys(), ["prod"]);
    }
}
