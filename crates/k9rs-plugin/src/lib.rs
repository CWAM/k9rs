//! Plugin engine for k9rs, Tier 0 (ADR-0006): full k9s `plugins.yaml` compatibility.
//!
//! This crate is pure logic. It loads plugin definitions, normalises shortcuts,
//! resolves which plugins bind in a view, expands variables, validates inputs,
//! and produces argv-level [`CommandSpec`]s. It never starts a process and never
//! builds a shell string; the binary executes the returned specs.
//!
//! Entry points: [`PluginSet::from_config`], [`PluginSet::plugins_for`],
//! [`Vars::from_selection`], [`required_inputs`] / [`validate_inputs`] and
//! [`build_command`].

pub mod command;
pub mod inputs;
pub mod key;
pub mod scope;
pub mod set;
pub mod vars;

pub use command::{
    CommandSpec, Interp, PipeError, build_command, interpreter, parse_pipe, runs_shell_script,
    split_words, unsafe_shell_values,
};
pub use inputs::{
    InputError, InputKind, InputSpec, check_definitions, required_inputs, validate_inputs,
};
pub use key::{KeyError, Shortcut, parse_shortcut};
pub use scope::{ALL_SCOPE, ScopeCtx, scope_matches, scopes_overlap};
pub use set::{PluginEntry, PluginSet, PluginWarning};
pub use vars::{ClusterInfo, NA, Selection, Vars};
