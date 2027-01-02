//! The namespace remembered per context in `state.yaml`.

use std::path::Path;

use k9rs_config::state::{SavedTab, StateError, StateFile};
use k9rs_core::Scope;

use crate::command::NsArg;
use crate::multi::Namespaces;

/// The namespace (`all`, `ns` or `ns1,ns2`) last active on `context`.
pub fn load(path: &Path, cluster: &str, context: &str) -> Option<String> {
    let state = StateFile::load(path).ok()?;
    let ns = state.context(cluster, context)?.namespace.clone();
    (!ns.is_empty()).then_some(ns)
}

/// The namespaces a context starts with: `-n`/`-A`, else those last active
/// on it, else the context's default.
pub(crate) fn starting(
    asked: Option<NsArg>,
    state: Option<&Path>,
    cluster: &str,
    context: &str,
    default: &str,
) -> Namespaces {
    asked
        .or_else(|| load(state?, cluster, context).map(|ns| NsArg::parse(&ns)))
        .map_or_else(
            || Scope::Namespace(default.to_owned()).into(),
            Namespaces::from,
        )
}

/// Remember `ns` for `context`.
///
/// An entry the k9s import wrote under the file-name-safe spelling is copied to
/// the exact one, so its other fields stay with the context.
///
/// # Errors
/// [`StateError`] when the file cannot be read or written.
pub fn save(path: &Path, cluster: &str, context: &str, ns: String) -> Result<(), StateError> {
    StateFile::update(path, |st| {
        let old = st.context(cluster, context).cloned().unwrap_or_default();
        st.contexts
            .entry(format!("{cluster}/{context}"))
            .or_insert(old)
            .namespace = ns;
    })
}

/// The command of the view last opened on `context`.
pub fn load_view(path: &Path, cluster: &str, context: &str) -> Option<String> {
    let state = StateFile::load(path).ok()?;
    let view = state.context(cluster, context)?.view.clone();
    (!view.is_empty()).then_some(view)
}

/// Remember the view of `context`.
///
/// # Errors
/// [`StateError`] when the file cannot be read or written.
pub fn save_view(path: &Path, cluster: &str, context: &str, view: &str) -> Result<(), StateError> {
    StateFile::update(path, |st| {
        let old = st.context(cluster, context).cloned().unwrap_or_default();
        view.clone_into(
            &mut st
                .contexts
                .entry(format!("{cluster}/{context}"))
                .or_insert(old)
                .view,
        );
    })
}

/// The tabs of `context` and the active one.
pub fn load_tabs(path: &Path, cluster: &str, context: &str) -> (Vec<SavedTab>, usize) {
    StateFile::load(path)
        .ok()
        .and_then(|s| s.context(cluster, context).cloned())
        .map_or_else(Default::default, |c| (c.tabs, c.active_tab))
}

/// Remember the tabs of `context`.
///
/// # Errors
/// [`StateError`] when the file cannot be read or written.
pub fn save_tabs(
    path: &Path,
    cluster: &str,
    context: &str,
    tabs: &[SavedTab],
    active: usize,
) -> Result<(), StateError> {
    StateFile::update(path, |st| {
        let old = st.context(cluster, context).cloned().unwrap_or_default();
        let entry = st
            .contexts
            .entry(format!("{cluster}/{context}"))
            .or_insert(old);
        entry.tabs = tabs.to_vec();
        entry.active_tab = active;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_colons_and_slashes_read_the_imported_entry_and_keep_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.yaml");
        std::fs::write(
            &path,
            "contexts:\n  arn-aws-eks/team-prod:\n    namespace: old\n    view: dp\n",
        )
        .expect("write");
        let (cluster, context) = ("arn:aws:eks", "team/prod");
        assert_eq!(load(&path, cluster, context).as_deref(), Some("old"));
        save(&path, cluster, context, "new".into()).expect("save");
        assert_eq!(load(&path, cluster, context).as_deref(), Some("new"));
        let state = StateFile::load(&path).expect("load");
        assert_eq!(state.context(cluster, context).expect("entry").view, "dp");
    }
}
