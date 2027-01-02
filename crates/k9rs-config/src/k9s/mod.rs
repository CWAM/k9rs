//! Typed models of the k9s file formats (ADR-0005).
//!
//! These mirror `internal/config` of k9s (pinned in [`K9S_COMPAT_COMMIT`]).
//! Unknown fields are tolerated when deserialising; use
//! [`crate::parse::parse_str`] to also get them reported as warnings.

pub mod context;
pub mod files;
pub mod settings;
pub mod skin;

pub use context::{
    ContextConfig, ContextConfigFile, ContextK9rs, ContextTls, FeatureGates, NamespaceConfig,
    ProxyConfig, ViewConfig,
};
pub use files::{
    Aliases, HotKey, HotKeys, Jump, Jumps, KeyList, KeymapFile, Plugin, PluginInput,
    PluginInputType, Plugins, Scalar, ViewSetting, Views,
};
pub use settings::{K9sFile, K9sSettings};
pub use skin::{Skin, SkinFile, parse_skin};

/// The k9s commit the models and compatibility tests are pinned to.
pub const K9S_COMPAT_COMMIT: &str = "8aff312";
