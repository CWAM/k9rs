//! `config.yaml` (the `k9s:` root).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A whole k9s `config.yaml`: `k9s: { ... }`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct K9sFile {
    /// The settings root.
    pub k9s: K9sSettings,
}

/// Contents of the `k9s:` key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct K9sSettings {
    /// Auto-refresh live (describe/yaml) views.
    pub live_view_auto_refresh: bool,
    /// GPU vendor column definitions.
    pub gpu_vendors: BTreeMap<String, GpuVendor>,
    /// Where screen dumps go.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub screen_dump_dir: String,
    /// Refresh rate in seconds.
    pub refresh_rate: f32,
    /// API server call timeout (Go duration, e.g. `15s`).
    pub api_server_timeout: String,
    /// Connection retries before giving up.
    pub max_conn_retry: i32,
    /// Refuse every mutating action.
    pub read_only: bool,
    /// Do not exit on Ctrl-C.
    pub no_exit_on_ctrl_c: bool,
    /// Default port-forward bind address.
    pub port_forward_address: String,
    /// UI toggles.
    pub ui: UiSettings,
    /// Skip the latest-release check.
    pub skip_latest_rev_check: bool,
    /// Disable pod counting in the namespace view.
    pub disable_pod_counting: bool,
    /// Node shell pod spec.
    pub shell_pod: Option<ShellPod>,
    /// Image scan integration.
    pub image_scans: ImageScans,
    /// Log viewer settings.
    pub logger: Logger,
    /// CPU/memory colouring thresholds.
    pub thresholds: Thresholds,
    /// View to open on start.
    pub default_view: String,
}

impl Default for K9sSettings {
    fn default() -> Self {
        Self {
            live_view_auto_refresh: false,
            gpu_vendors: BTreeMap::new(),
            screen_dump_dir: String::new(),
            refresh_rate: 2.0,
            api_server_timeout: "15s".to_owned(),
            max_conn_retry: 5,
            read_only: false,
            no_exit_on_ctrl_c: false,
            port_forward_address: "localhost".to_owned(),
            ui: UiSettings::default(),
            skip_latest_rev_check: false,
            disable_pod_counting: false,
            shell_pod: None,
            image_scans: ImageScans::default(),
            logger: Logger::default(),
            thresholds: Thresholds::default(),
            default_view: String::new(),
        }
    }
}

/// A GPU vendor entry: either `vendor/domain` shorthand or an explicit pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GpuVendor {
    /// Shorthand string, e.g. `nvidia.com/gpu`.
    Name(String),
    /// Explicit vendor and model.
    Detail {
        /// Vendor resource name.
        vendor: String,
        /// Model label.
        model: String,
    },
}

/// `ui:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct UiSettings {
    /// Enable mouse support.
    pub enable_mouse: bool,
    /// Hide the header.
    pub headless: bool,
    /// Hide the logo.
    pub logoless: bool,
    /// Hide the breadcrumbs.
    pub crumbsless: bool,
    /// Skip the splash screen.
    pub splashless: bool,
    /// Do not use icons.
    pub no_icons: bool,
    /// Update tables reactively.
    pub reactive: bool,
    /// Skin name.
    pub skin: String,
    /// Logo name.
    pub logo: String,
    /// Open detail views full screen.
    pub defaults_to_full_screen: bool,
    /// Use the full GVR in table titles.
    #[serde(rename = "useFullGVRTitle")]
    pub use_full_gvr_title: bool,
    /// Invert the colours.
    pub invert: bool,
    /// Mark rows with recent `Warning` events in an `EV` column (k9rs). Costs
    /// an events watch per open table.
    pub event_markers: bool,
}

/// `shellPod:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct ShellPod {
    /// Image.
    pub image: String,
    /// Command.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Arguments.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Namespace.
    pub namespace: String,
    /// Resource limits (`cpu`, `memory`).
    pub limits: BTreeMap<String, String>,
    /// Labels.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// Image pull secrets.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub image_pull_secrets: Vec<LocalObjectReference>,
    /// Image pull policy.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image_pull_policy: String,
    /// Allocate a TTY.
    pub tty: bool,
    /// Host path volumes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub host_path_volume: Vec<HostPathVolume>,
}

/// A `{name: ...}` reference to a secret.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LocalObjectReference {
    /// Secret name.
    pub name: String,
}

/// A host-path volume mount.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct HostPathVolume {
    /// Volume name.
    pub name: String,
    /// Mount path in the container.
    pub mount_path: String,
    /// Path on the host.
    pub host_path: String,
    /// Mount read-only.
    pub read_only: bool,
}

/// `imageScans:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ImageScans {
    /// Enable scanning.
    pub enable: bool,
    /// Namespace of the scanner.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    /// Exclusions.
    pub exclusions: ScanExclusions,
}

/// Image-scan exclusions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ScanExclusions {
    /// Excluded namespaces.
    pub namespaces: Vec<String>,
    /// Excluded label key → values.
    pub labels: BTreeMap<String, Vec<String>>,
}

/// `logger:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Logger {
    /// Initial tail line count.
    pub tail: i64,
    /// In-memory buffer size (lines).
    pub buffer: i32,
    /// Since-seconds window (`-1` = tail).
    pub since_seconds: i64,
    /// Wrap long lines.
    pub text_wrap: bool,
    /// Disable autoscroll.
    pub disable_autoscroll: bool,
    /// Lock the column.
    pub column_lock: bool,
    /// Show timestamps.
    pub show_time: bool,
    /// Streaming channel buffer size.
    pub log_buffer_size: i32,
}

impl Default for Logger {
    fn default() -> Self {
        Self {
            tail: 100,
            buffer: 5000,
            since_seconds: -1,
            text_wrap: false,
            disable_autoscroll: false,
            column_lock: false,
            show_time: false,
            log_buffer_size: 50,
        }
    }
}

/// `thresholds:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Thresholds {
    /// CPU thresholds.
    pub cpu: Severity,
    /// Memory thresholds.
    pub memory: Severity,
}

/// Warn/critical percentages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Severity {
    /// Critical percentage.
    pub critical: i32,
    /// Warning percentage.
    pub warn: i32,
}

impl Default for Severity {
    fn default() -> Self {
        Self {
            critical: 90,
            warn: 70,
        }
    }
}
