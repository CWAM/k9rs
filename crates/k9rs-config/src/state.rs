//! `state.yaml`: runtime state that is not configuration (ADR-0005).
//!
//! Active namespace and view per context live here, never in `config.yaml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::parse::{ConfigError, load_file};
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
}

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
}
