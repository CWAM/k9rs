//! `state.yaml`: runtime state that is not configuration (ADR-0005).
//!
//! Active namespace and view, favourite namespaces and saved port-forwards per
//! context live here, never in `config.yaml` (ADR-0011). All writes go through
//! [`StateFile::update`], which keeps fields this version does not know.

use k9rs_core::fs::write_atomic_private;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::parse::{ConfigError, load_file};
use crate::paths::sanitize_name;
use crate::paths::{Env, state_dir_in};

/// File name inside the state dir.
pub const STATE_FILE: &str = "state.yaml";

/// Contents of `state.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StateFile {
    /// Per-context state keyed by `cluster/context`.
    pub contexts: BTreeMap<String, ContextState>,
    /// Filters saved with `ctrl-s`, per resource (plural), oldest first.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub filters: BTreeMap<String, Vec<String>>,
    /// Resources (plural) whose tables hide completed rows (`shift-h`).
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub hide_completed: BTreeSet<String>,
    /// Pinned contexts, in key order (`alt-1` first).
    pub pinned_contexts: Vec<String>,
    /// The column choice of a resource's tables (`shift-c`), per resource
    /// (plural).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub columns: BTreeMap<String, ColumnLayout>,
    /// Commands the log pipe has run, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pipe_history: Vec<String>,
    /// Keys this version does not know, kept when rewriting.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Which columns a table shows, and in what order. A column in neither list
/// keeps its default: shown unless it is a wide one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ColumnLayout {
    /// Columns shown, in order.
    pub shown: Vec<String>,
    /// Columns hidden.
    pub hidden: Vec<String>,
}

/// State remembered per context.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContextState {
    /// Last active namespace.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    /// Last active view.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub view: String,
    /// Favourite namespaces (keys `1`..`9`), most recently added first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub favorites: Vec<String>,
    /// Tabs and split panes (`k9rs.restore_tabs`); empty for a single view.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<SavedTab>,
    /// Index of the tab that was active.
    #[serde(skip_serializing_if = "is_zero")]
    pub active_tab: usize,
    /// Port-forwards to remember.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub port_forwards: Vec<SavedForwardConfig>,
    /// Keys this version does not know, kept when rewriting.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A remembered tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SavedTab {
    /// `stacked` for panes above each other; empty for side by side.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub split: String,
    /// Index of the focused pane.
    pub focus: usize,
    /// The panes.
    pub panes: Vec<SavedPane>,
}

/// What one pane showed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SavedPane {
    /// The command that opens the view.
    pub view: String,
    /// Its namespace (`all`, `ns` or `ns1,ns2`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    /// Its `/` filter.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub filter: String,
}

/// A remembered port-forward. Mirrors `k9rs_kube::portforward::SavedForward`
/// (this crate does not depend on kube; the binary converts).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SavedForwardConfig {
    /// `pod`, `service` or `workload`.
    pub kind: String,
    /// For `workload`: `group/version/resource`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gvr: Option<String>,
    /// Namespace.
    pub namespace: String,
    /// Object name.
    pub name: String,
    /// Remote port.
    pub container_port: u16,
    /// Local address; empty means `localhost`.
    pub local_address: String,
    /// Local port.
    pub local_port: u16,
    /// Container the port belongs to; empty when unknown.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub container: String,
    /// Keys this version does not know, kept when rewriting.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Why `state.yaml` was not updated.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    /// The existing file cannot be read, so it is left alone.
    #[error("not overwriting {}: {}", .0.display(), .1.summary())]
    Unreadable(PathBuf, Box<ConfigError>),
    /// The new contents could not be serialised.
    #[error("cannot serialise state: {0}")]
    Serialise(String),
    /// Writing failed.
    #[error("cannot write {}: {}", .0.display(), .1)]
    Write(PathBuf, std::io::Error),
}

/// Serialises read-modify-write cycles within the process.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

impl StateFile {
    /// Path of the state file in `env`.
    pub fn path_in(env: &Env) -> Option<PathBuf> {
        state_dir_in(env).map(|d| d.join(STATE_FILE))
    }

    /// Load from `path`; a missing file is the default state.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        load_file::<Self>(path).map(|l| l.value)
    }

    /// The state of `context` on `cluster`, under its `cluster/context` key.
    /// Falls back to the file-name-safe spelling, which is what the k9s import
    /// writes (it only sees k9s's directory names).
    pub fn context(&self, cluster: &str, context: &str) -> Option<&ContextState> {
        self.contexts
            .get(&format!("{cluster}/{context}"))
            .or_else(|| {
                self.contexts.get(&format!(
                    "{}/{}",
                    sanitize_name(cluster),
                    sanitize_name(context)
                ))
            })
    }

    /// Load `path`, apply `change` and write it back atomically. An existing
    /// file that cannot be parsed is never replaced.
    pub fn update(path: &Path, change: impl FnOnce(&mut Self)) -> Result<(), StateError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state =
            Self::load(path).map_err(|e| StateError::Unreadable(path.to_owned(), Box::new(e)))?;
        change(&mut state);
        let text =
            serde_saphyr::to_string(&state).map_err(|e| StateError::Serialise(e.to_string()))?;
        write_atomic_private(path, text.as_bytes())
            .map_err(|e| StateError::Write(path.to_owned(), e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SEC-11: the state holds pipe history; it is private, and a symlinked
    /// state file stays one.
    #[cfg(unix)]
    #[test]
    fn update_writes_a_private_file_through_a_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let d = tempfile::tempdir().unwrap();
        let (real, link) = (d.path().join("real.yaml"), d.path().join(STATE_FILE));
        std::fs::write(&real, "pinned: [a]\n").unwrap();
        std::fs::set_permissions(&real, PermissionsExt::from_mode(0o644)).unwrap();
        symlink(&real, &link).unwrap();
        StateFile::update(&link, |_| {}).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn update_keeps_unknown_fields() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(STATE_FILE);
        std::fs::write(
            &p,
            "pinned: [a, b]\ncontexts:\n  c/x:\n    namespace: demo\n    history: {depth: 3}\n    \
             port_forwards:\n    - {kind: pod, namespace: n, name: web, container_port: 80, note: hi}\n",
        )
        .unwrap();
        StateFile::update(&p, |s| {
            s.contexts.entry("c/x".into()).or_default().view = "dp".into();
        })
        .unwrap();
        let s = StateFile::load(&p).unwrap();
        assert_eq!(s.extra["pinned"], serde_json::json!(["a", "b"]));
        let c = s.context("c", "x").unwrap();
        assert_eq!((c.namespace.as_str(), c.view.as_str()), ("demo", "dp"));
        assert_eq!(c.extra["history"], serde_json::json!({"depth": 3}));
        assert_eq!(c.port_forwards[0].extra["note"], "hi");
    }

    #[test]
    fn an_unreadable_file_is_not_replaced() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(STATE_FILE);
        std::fs::write(&p, "contexts: [oops\n").unwrap();
        assert!(StateFile::update(&p, |_| {}).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "contexts: [oops\n");
    }

    #[test]
    fn lookup_falls_back_to_the_imported_spelling() {
        let mut s = StateFile::default();
        s.contexts.entry("a-b/c-d".into()).or_default().namespace = "n".into();
        assert_eq!(s.context("a:b", "c/d").unwrap().namespace, "n");
        assert!(s.context("a", "c").is_none());
    }
}
