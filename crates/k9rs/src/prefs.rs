//! What `config.yaml` (and the context's own) asks of the running app, and the
//! settings k9rs cannot honour.

use std::path::Path;
use std::time::Duration;

use k9rs_config::K9rsConfig;
use k9rs_config::k9s::K9sSettings;
use k9rs_config::k9s::settings::{GpuVendor, Severity};
use k9rs_tui::chrome::ChromeOptions;
use k9rs_tui::widgets::UsageLevels;

use crate::config_errors::{self, Problem};

/// How the TUI looks and behaves.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prefs {
    /// Header, logo and breadcrumbs switches.
    pub chrome: ChromeOptions,
    /// Custom logo lines; empty for the built-in one.
    pub logo: Vec<String>,
    /// Detail and log views take the whole screen.
    pub full_screen: bool,
    /// Colouring of CPU and memory percentages.
    pub levels: UsageLevels,
    /// `screenDumpDir`, for saved tables.
    pub screen_dump_dir: String,
}

impl Prefs {
    /// The preferences of `settings`; `context_logo` (the context's `logo`)
    /// replaces `ui.logo`, as in k9s.
    pub fn new(settings: &K9sSettings, context_logo: &str) -> Self {
        let ui = &settings.ui;
        let art = [context_logo, &ui.logo]
            .into_iter()
            .find(|a| !a.trim().is_empty())
            .unwrap_or_default();
        Self {
            chrome: ChromeOptions {
                headless: ui.headless,
                logoless: ui.logoless,
                crumbsless: ui.crumbsless,
            },
            logo: art.trim_end().lines().map(str::to_owned).collect(),
            full_screen: ui.defaults_to_full_screen,
            levels: UsageLevels {
                cpu: levels(settings.thresholds.cpu),
                memory: levels(settings.thresholds.memory),
            },
            screen_dump_dir: settings.screen_dump_dir.clone(),
        }
    }
}

/// k9s replaces a percentage outside 1..=100 by the default.
fn levels(s: Severity) -> (i32, i32) {
    let valid = |v: i32, default| if (1..=100).contains(&v) { v } else { default };
    (valid(s.warn, 70), valid(s.critical, 90))
}

/// `apiServerTimeout`, a Go duration.
pub fn api_timeout(settings: &K9sSettings) -> Option<Duration> {
    let d: jiff::SignedDuration = settings.api_server_timeout.trim().parse().ok()?;
    Duration::try_from(d).ok().filter(|d| !d.is_zero())
}

/// The resource names of `gpuVendors`.
pub fn gpu_resources(settings: &K9sSettings) -> Vec<String> {
    settings
        .gpu_vendors
        .values()
        .map(|v| match v {
            GpuVendor::Name(n) => n.clone(),
            GpuVendor::Detail { vendor, .. } => vendor.clone(),
        })
        .collect()
}

/// One problem per setting that is set to something k9rs will not do, placed in
/// `file` when that is known. Values that k9s writes by default are never
/// reported: every imported file has them.
pub fn unsupported(config: &K9rsConfig, file: Option<&Path>) -> Vec<Problem> {
    let default = K9sSettings::default();
    let source = file.and_then(|f| std::fs::read_to_string(f).ok());
    let mut out = Vec::new();
    let mut report = |key: &str, why: &str| {
        let file = file.map_or_else(|| "config.yaml".to_owned(), |f| f.display().to_string());
        let mut p = Problem::new(file, format!("{key} is not supported: {why}"));
        let at = source
            .as_deref()
            .and_then(|s| config_errors::locate(s, &format!("k9s.{key}")));
        if let Some((line, column)) = at {
            (p.line, p.column) = (Some(line), Some(column));
        }
        out.push(p);
    };
    if config.max_conn_retry != default.max_conn_retry {
        report(
            "maxConnRetry",
            "k9rs does not quit when it loses the cluster; it marks the data stale and keeps \
             reconnecting",
        );
    }
    if config.image_scans.enable {
        report("imageScans", "k9rs has no image scanner");
    }
    if api_timeout(config).is_none() {
        report(
            "apiServerTimeout",
            "this is not a duration such as 15s or 2m",
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(yaml: &str) -> K9rsConfig {
        serde_saphyr::from_str(yaml).unwrap()
    }

    #[test]
    fn only_non_default_values_are_reported() {
        let found = unsupported(&K9rsConfig::default(), None);
        assert!(found.is_empty(), "{found:?}");
        let c = config(
            "k9s:\n  maxConnRetry: 9\n  apiServerTimeout: soon\n  imageScans: {enable: true}\n",
        );
        assert_eq!(unsupported(&c, None).len(), 3);
    }

    #[test]
    fn values_are_read_as_k9s_does() {
        let c = config(
            "k9s:\n  apiServerTimeout: 2m0s\n  gpuVendors: {x: acme.com/gpu}\n  thresholds:\n    \
             cpu: {warn: 40, critical: 200}\n  ui: {logo: \"a\\nb\\n\", crumbsless: true}\n",
        );
        assert_eq!(api_timeout(&c), Some(Duration::from_secs(120)));
        assert_eq!(gpu_resources(&c), ["acme.com/gpu"]);
        let p = Prefs::new(&c, "");
        assert_eq!(p.levels.cpu, (40, 90));
        assert_eq!(p.logo, ["a", "b"]);
        assert!(p.chrome.crumbsless);
        assert_eq!(Prefs::new(&c, "ctx").logo, ["ctx"]);
    }
}
