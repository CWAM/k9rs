//! Platform directories for k9rs (the single owner of file locations).
//!
//! All lookups go through [`Env`] so tests (and the importer) can simulate
//! Linux/macOS/Windows layouts with temp dirs.

use k9rs_core::fs::expand_home;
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

/// Sub-directory of the config dir holding per-context files, as in k9s.
pub const CLUSTERS_DIR: &str = "clusters";

/// One path component for a cluster or context name. Like k9s, a run of `:`
/// and `/` becomes a single `-`; other characters that are not safe in a file
/// name become `-` too, and leading dots are dropped (no traversal).
pub fn sanitize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut separator = false;
    for c in name.chars() {
        if matches!(c, ':' | '/') {
            if !separator {
                out.push('-');
            }
            separator = true;
            continue;
        }
        separator = false;
        out.push(
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | '+') {
                c
            } else {
                '-'
            },
        );
    }
    match out.trim_start_matches('.') {
        "" => "_".to_owned(),
        s => s.to_owned(),
    }
}

/// The directory of the files of one context:
/// `<config dir>/clusters/<cluster>/<context>` (ADR-0011, as k9s lays it out).
pub fn context_dir(config_dir: &Path, cluster: &str, context: &str) -> PathBuf {
    config_dir
        .join(CLUSTERS_DIR)
        .join(sanitize_name(cluster))
        .join(sanitize_name(context))
}

/// The per-context config of `cluster`/`context`:
/// [`context_dir`]`/config.yaml`.
pub fn context_config_path(config_dir: &Path, cluster: &str, context: &str) -> PathBuf {
    context_dir(config_dir, cluster, context).join(crate::k9rs::CONFIG_FILE)
}

/// Where screen dumps (saved logs and the like) go: `screenDumpDir` when set
/// (`~/` is the home directory), else `<state dir>/screen-dumps`, with
/// `<cluster>/<context>` below it as in k9s. The one owner of this location.
pub fn screen_dump_dir(env: &Env, configured: &str, context: Option<(&str, &str)>) -> PathBuf {
    // `~/…` without a known home falls back like an unset value.
    let usable = !configured.is_empty() && (env.home.is_some() || !configured.starts_with("~/"));
    let base = usable
        .then(|| expand_home(configured, env.home.as_deref()))
        .or_else(|| state_dir_in(env).map(|d| d.join("screen-dumps")))
        .unwrap_or_else(std::env::temp_dir);
    match context {
        Some((cluster, context)) => base
            .join(sanitize_name(cluster))
            .join(sanitize_name(context)),
        None => base,
    }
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
    fn screen_dumps_follow_the_setting() {
        let e = Env::new(Os::Linux, "/h");
        let at = |c: &str, x| screen_dump_dir(&e, c, x);
        assert_eq!(at("", None), Path::new("/h/.local/state/k9rs/screen-dumps"));
        assert_eq!(at("~/d", None), Path::new("/h/d"));
        assert_eq!(at("/d", Some(("a:b", "c"))), Path::new("/d/a-b/c"));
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
    fn context_config_paths_follow_k9s_and_cannot_escape() {
        let d = Path::new("/c");
        assert_eq!(
            context_config_path(d, "eks", "prod"),
            Path::new("/c/clusters/eks/prod/config.yaml")
        );
        // k9s: `[:/]+` is one dash.
        assert_eq!(
            sanitize_name("arn:aws:eks:eu:1:cluster/x"),
            "arn-aws-eks-eu-1-cluster-x"
        );
        assert_eq!(sanitize_name("https://h:6443"), "https-h-6443");
        for evil in ["..", "../..", "a/../../b", ""] {
            let n = sanitize_name(evil);
            assert!(!n.contains('/') && n != ".." && !n.is_empty(), "{n:?}");
            assert_eq!(sanitize_name(&n), n, "idempotent");
        }
    }

    #[test]
    fn dirs_end_in_app_name() {
        if let Some(d) = config_dir() {
            assert!(d.to_string_lossy().contains("k9rs"));
        }
    }
}
