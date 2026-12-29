//! What flows need from the environment besides the cluster.

use std::sync::{Arc, Mutex};

use k9rs_plugin::PluginSet;

use super::{InlineSuspend, Suspend};
use crate::drafts::Drafts;
use crate::keys::Keys;
use crate::plugin_exec::{Runner, SystemRunner};

// ------------------------------------------------------------------ runtime

/// Everything flows need from the environment besides the cluster.
#[derive(Clone)]
pub struct Runtime {
    /// How to give the terminal to a child process.
    pub suspend: Arc<dyn Suspend>,
    /// How to start plugin processes.
    pub runner: Arc<dyn Runner>,
    /// The editor command line (`$KUBE_EDITOR`, `$EDITOR`, `vi`).
    pub editor: String,
    /// Loaded plugins.
    pub plugins: Arc<PluginSet>,
    /// The key bindings, for footer hints and help.
    pub keys: Arc<Keys>,
    /// Where edits that did not reach the cluster are kept.
    pub drafts: Drafts,
    /// Plugins that already got their one-time warning.
    pub warned: Arc<Mutex<std::collections::HashSet<String>>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            suspend: Arc::new(InlineSuspend),
            runner: Arc::new(SystemRunner),
            editor: crate::editor::resolve_editor(|k| std::env::var(k).ok()),
            plugins: Arc::new(PluginSet::default()),
            keys: Arc::default(),
            drafts: Drafts::default(),
            warned: Arc::default(),
        }
    }
}
