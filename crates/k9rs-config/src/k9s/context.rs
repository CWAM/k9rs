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
    /// Settings only k9rs understands (as `k9rs:` in `config.yaml`, ADR-0005).
    #[serde(skip_serializing_if = "ContextK9rs::is_default")]
    pub k9rs: ContextK9rs,
}

/// Contents of the `k9rs:` key of a per-context file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContextK9rs {
    /// TLS workarounds for this context's API server (ADR-0016).
    pub tls: ContextTls,
}

impl ContextK9rs {
    /// Is nothing set?
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

// Idea from sofka (https://github.com/nklmilojevic/sofka, src/legacy_tls.rs
// and src/server_tls.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026
// Nikola Milojević; per context, not global, in k9rs (ADR-0016).
/// `k9rs.tls:` of a per-context file: workarounds for API servers the
/// standard TLS client cannot reach. All off by default; each one weakens a
/// check, so turn on only the one a server needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContextTls {
    /// Present an X.509 v1 client certificate from the kubeconfig's
    /// `client-certificate(-data)`, which is refused otherwise. Like
    /// `--allow-v1-client-cert`.
    pub allow_v1_client_cert: bool,
    /// Never resume a TLS session: for API servers that answer a resumed
    /// one with 401 Unauthorized. Like `--no-tls-resumption`.
    pub no_tls_resumption: bool,
    /// Accept a server certificate that is byte for byte a certificate of
    /// the kubeconfig's `certificate-authority(-data)`, as `tsh proxy kube`
    /// serves, once standard verification has failed only for that reason
    /// and the certificate passes the other checks. No command-line flag.
    pub trust_exact_server_cert: bool,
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
