//! Platform directories for k9rs (the single owner of file locations).

use std::path::PathBuf;

use etcetera::{AppStrategy, AppStrategyArgs, choose_app_strategy};

fn strategy() -> Option<impl AppStrategy> {
    choose_app_strategy(AppStrategyArgs {
        top_level_domain: String::new(),
        author: String::new(),
        app_name: "k9rs".to_owned(),
    })
    .ok()
}

/// Directory holding `config.yaml`, skins, plugins (XDG config on Linux/macOS).
pub fn config_dir() -> Option<PathBuf> {
    strategy().map(|s| s.config_dir())
}

/// Directory for logs and other state (XDG state dir; falls back to the data dir
/// on platforms without one).
pub fn state_dir() -> Option<PathBuf> {
    strategy().map(|s| s.state_dir().unwrap_or_else(|| s.data_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirs_end_in_app_name() {
        if let Some(d) = config_dir() {
            assert!(d.to_string_lossy().contains("k9rs"));
        }
    }
}
