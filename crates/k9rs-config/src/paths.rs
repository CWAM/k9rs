//! Platform directories for k9rs (the single owner of file locations).
//!
//! All lookups go through [`Env`] so tests (and the importer) can simulate
//! Linux/macOS/Windows layouts with temp dirs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Operating system family, for path conventions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    /// Linux and other XDG systems.
    Linux,
    /// macOS.
    MacOs,
    /// Windows.
    Windows,
}

impl Os {
    /// The OS this binary was built for.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// The slice of the process environment k9rs cares about.
#[derive(Debug, Clone)]
pub struct Env {
    /// OS family.
    pub os: Os,
    /// Home directory.
    pub home: Option<PathBuf>,
    vars: BTreeMap<String, String>,
}

impl Env {
    /// An empty environment (tests).
    pub fn new(os: Os, home: impl Into<PathBuf>) -> Self {
        Self {
            os,
            home: Some(home.into()),
            vars: BTreeMap::new(),
        }
    }

    /// Capture the real process environment.
    pub fn from_process() -> Self {
        let vars = std::env::vars()
            .filter(|(k, _)| {
                k.starts_with("K9S_")
                    || k.starts_with("K9RS_")
                    || k.starts_with("XDG_")
                    || matches!(
                        k.as_str(),
                        "KUBECONFIG" | "LOCALAPPDATA" | "APPDATA" | "HOME"
                    )
            })
            .collect();
        Self {
            os: Os::current(),
            home: etcetera::home_dir().ok(),
            vars,
        }
    }

    /// Builder: set a variable.
    #[must_use]
    pub fn with_var(mut self, k: &str, v: impl Into<String>) -> Self {
        self.vars.insert(k.to_owned(), v.into());
        self
    }

    /// A variable's value; unset and empty are both `None`.
    pub fn var(&self, k: &str) -> Option<&str> {
        self.vars
            .get(k)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// `$name` as an absolute path (relative values are ignored, per the XDG spec).
    fn abs_var(&self, k: &str) -> Option<PathBuf> {
        self.var(k).map(PathBuf::from).filter(|p| p.is_absolute())
    }

    /// `$HOME/rel`.
    pub fn home_join(&self, rel: impl AsRef<Path>) -> Option<PathBuf> {
        self.home.as_ref().map(|h| h.join(rel))
    }

    /// The base directory k9s (via `adrg/xdg`) and k9rs use for *config*.
    pub fn xdg_config_home(&self) -> Option<PathBuf> {
        if let Some(p) = self.abs_var("XDG_CONFIG_HOME") {
            return Some(p);
        }
        match self.os {
            Os::Linux => self.home_join(".config"),
            Os::MacOs => self.home_join("Library/Application Support"),
            Os::Windows => self
                .abs_var("LOCALAPPDATA")
                .or_else(|| self.home_join("AppData/Local")),
        }
    }

    /// The base directory for *data* (`$XDG_DATA_HOME` or platform default).
    pub fn xdg_data_home(&self) -> Option<PathBuf> {
        if let Some(p) = self.abs_var("XDG_DATA_HOME") {
            return Some(p);
        }
        match self.os {
            Os::Linux => self.home_join(".local/share"),
            Os::MacOs => self.home_join("Library/Application Support"),
            Os::Windows => self
                .abs_var("LOCALAPPDATA")
                .or_else(|| self.home_join("AppData/Local")),
        }
    }

    /// The base directory for *state* (`$XDG_STATE_HOME` or platform default).
    pub fn xdg_state_home(&self) -> Option<PathBuf> {
        if let Some(p) = self.abs_var("XDG_STATE_HOME") {
            return Some(p);
        }
        match self.os {
            Os::Linux | Os::MacOs => self.home_join(".local/state"),
            Os::Windows => self
                .abs_var("LOCALAPPDATA")
                .or_else(|| self.home_join("AppData/Local")),
        }
    }
}

/// k9rs config directory in `env`: `$K9RS_CONFIG_DIR`, else `<xdg config>/k9rs`
/// (macOS: `~/Library/Application Support/k9rs`).
pub fn config_dir_in(env: &Env) -> Option<PathBuf> {
    env.abs_var("K9RS_CONFIG_DIR")
        .or_else(|| env.xdg_config_home().map(|d| d.join("k9rs")))
}

/// k9rs state directory in `env`: `$K9RS_STATE_DIR`, else `<xdg state>/k9rs`.
pub fn state_dir_in(env: &Env) -> Option<PathBuf> {
    env.abs_var("K9RS_STATE_DIR")
        .or_else(|| env.xdg_state_home().map(|d| d.join("k9rs")))
}

/// Directory holding `config.yaml`, skins, plugins (real process environment).
pub fn config_dir() -> Option<PathBuf> {
    config_dir_in(&Env::from_process())
}

/// Directory for logs and state (real process environment).
pub fn state_dir() -> Option<PathBuf> {
    state_dir_in(&Env::from_process())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_defaults_and_xdg() {
        let e = Env::new(Os::Linux, "/h");
        assert_eq!(config_dir_in(&e), Some("/h/.config/k9rs".into()));
        assert_eq!(state_dir_in(&e), Some("/h/.local/state/k9rs".into()));
        let e = e
            .with_var("XDG_CONFIG_HOME", "/x")
            .with_var("XDG_STATE_HOME", "rel");
        assert_eq!(config_dir_in(&e), Some("/x/k9rs".into()));
        assert_eq!(state_dir_in(&e), Some("/h/.local/state/k9rs".into()));
    }

    #[test]
    fn macos_uses_library() {
        let e = Env::new(Os::MacOs, "/Users/me");
        assert_eq!(
            config_dir_in(&e),
            Some("/Users/me/Library/Application Support/k9rs".into())
        );
    }

    #[test]
    fn dirs_end_in_app_name() {
        if let Some(d) = config_dir() {
            assert!(d.to_string_lossy().contains("k9rs"));
        }
    }
}
