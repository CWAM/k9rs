//! Per-context config: `clusters/<cluster>/<context>/config.yaml`, in k9s's
//! data dir and in the k9rs config dir ([`crate::paths::context_config_path`]).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A per-context `config.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContextConfigFile {
    /// The settings root.
    pub k9s: ContextConfig,
}

/// Contents of the `k9s:` key of a per-context file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct ContextConfig {
    /// Cluster name.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cluster: String,
    /// Per-context read-only override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// Per-context skin.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub skin: String,
    /// Per-context logo.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub logo: String,
    /// Proxy settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,
    /// Namespace preferences.
    pub namespace: NamespaceConfig,
    /// View preferences.
    pub view: ViewConfig,
    /// Feature gates.
    pub feature_gates: FeatureGates,
    /// Port-forward bind address override.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub port_forward_address: String,
}

/// `proxy:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProxyConfig {
    /// Proxy address.
    pub address: String,
}

/// `namespace:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct NamespaceConfig {
    /// Last active namespace (state, not config — see ADR-0005).
    pub active: String,
    /// Keep the favourites list fixed.
    pub lock_favorites: bool,
    /// Favourite namespaces.
    pub favorites: Vec<String>,
}

/// `view:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ViewConfig {
    /// Last active view (state, not config — see ADR-0005).
    pub active: String,
}

/// `featureGates:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct FeatureGates {
    /// Enable the node shell.
    pub node_shell: bool,
}
