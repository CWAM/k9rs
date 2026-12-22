//! Loading and merging kubeconfig files.
//!
//! [`Kubeconfigs`] merges any number of files with `KUBECONFIG` semantics (as
//! implemented by [`kube::config::Kubeconfig::merge`]): the first file to set
//! `current-context` wins, and for duplicate cluster/user/context names only the
//! first definition is kept.
//!
//! Credentials never appear in `Debug`/`Display` output of anything in this
//! module: [`ContextInfo`] holds names only, and [`Kubeconfigs`] prints only its
//! source paths and context names.

use std::fmt;
use std::path::{Path, PathBuf};

use std::hash::{DefaultHasher, Hash, Hasher};

use kube::config::{ExecInteractiveMode, Kubeconfig};

use crate::error::{Error, Result};

/// One context of a kubeconfig, without credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextInfo {
    /// Context name.
    pub name: String,
    /// Cluster name the context points at.
    pub cluster: String,
    /// User (auth info) name, if set.
    pub user: Option<String>,
    /// Default namespace of the context, if set.
    pub namespace: Option<String>,
    /// API server URL of the cluster, if it can be resolved.
    pub server: Option<String>,
}

/// Merged kubeconfig files.
#[derive(Clone, Default)]
pub struct Kubeconfigs {
    merged: Kubeconfig,
    sources: Vec<PathBuf>,
    /// The paths and globs asked for (tilde expanded), loaded or not.
    inputs: Vec<PathBuf>,
}

/// Hashes of what a context connects to and as whom, to notice changes without
/// exposing any of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextFingerprint {
    /// The cluster entry (server, certificate authority, proxy) and its name.
    pub cluster: u64,
    /// The user entry (credentials) and its name.
    pub user: u64,
}

#[allow(clippy::missing_fields_in_debug)] // the merged config holds credentials
impl fmt::Debug for Kubeconfigs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kubeconfigs")
            .field("sources", &self.sources)
            .field(
                "contexts",
                &self
                    .contexts()
                    .into_iter()
                    .map(|c| c.name)
                    .collect::<Vec<_>>(),
            )
            .field("current_context", &self.current_context())
            .finish()
    }
}

impl Kubeconfigs {
    /// Load and merge files. Each entry is a path or a glob pattern
    /// (`~/.kube/configs/*.yaml`); a leading `~/` is expanded. Entries are
    /// processed in order and glob matches in sorted order. Paths that do not
    /// exist are skipped, as `kubectl` does; files that exist but cannot be read
    /// or parsed are errors.
    pub fn load<P: AsRef<Path>>(paths_or_globs: &[P]) -> Result<Self> {
        let mut files = Vec::new();
        let mut inputs = Vec::new();
        for entry in paths_or_globs {
            let raw = entry.as_ref().to_string_lossy().into_owned();
            let expanded = expand_tilde(&raw);
            inputs.push(PathBuf::from(&expanded));
            if has_glob_meta(&expanded) {
                let paths = glob::glob(&expanded).map_err(|_| Error::Pattern(raw.clone()))?;
                // Unreadable directory entries are skipped like missing files.
                files.extend(paths.filter_map(std::result::Result::ok));
            } else {
                files.push(PathBuf::from(expanded));
            }
        }
        let mut out = Self::load_files(files)?;
        out.inputs = inputs;
        Ok(out)
    }

    /// Read the same paths and globs again.
    ///
    /// # Errors
    /// Like [`load`](Self::load): a file caught half-written does not parse.
    pub fn reload(&self) -> Result<Self> {
        Self::load(&self.inputs)
    }

    /// The paths and glob patterns given to [`load`](Self::load), including
    /// files that did not exist (yet).
    pub fn inputs(&self) -> &[PathBuf] {
        &self.inputs
    }

    /// A fingerprint of `context`; `None` if it does not exist.
    pub fn fingerprint(&self, context: &str) -> Option<ContextFingerprint> {
        let ctx = self
            .merged
            .contexts
            .iter()
            .find(|c| c.name == context)?
            .context
            .as_ref()?;
        let hash = |name: &str, entry: Option<String>| {
            let mut h = DefaultHasher::new();
            (name, entry).hash(&mut h);
            h.finish()
        };
        let user = ctx.user.clone().unwrap_or_default();
        Some(ContextFingerprint {
            cluster: hash(
                &ctx.cluster,
                self.merged
                    .clusters
                    .iter()
                    .find(|c| c.name == ctx.cluster)
                    .and_then(|c| serde_json::to_string(&c.cluster).ok()),
            ),
            user: hash(
                &user,
                self.merged
                    .auth_infos
                    .iter()
                    .find(|u| u.name == user)
                    .and_then(|u| serde_json::to_string(&u.auth_info).ok()),
            ),
        })
    }

    /// The `interactiveMode` of the exec plugin of `context`'s user; `None` if
    /// that user has no exec plugin. An unset mode is `IfAvailable`, as in
    /// client-go.
    pub(crate) fn exec_mode(&self, context: &str) -> Option<ExecInteractiveMode> {
        let user = self
            .merged
            .contexts
            .iter()
            .find(|c| c.name == context)?
            .context
            .as_ref()?
            .user
            .clone()?;
        let exec = self
            .merged
            .auth_infos
            .iter()
            .find(|u| u.name == user)?
            .auth_info
            .as_ref()?
            .exec
            .as_ref()?;
        Some(
            exec.interactive_mode
                .clone()
                .unwrap_or(ExecInteractiveMode::IfAvailable),
        )
    }

    /// The merged config with every exec plugin told never to prompt: it gets
    /// no terminal, and what it writes to stderr is captured.
    pub(crate) fn non_interactive(&self) -> Kubeconfig {
        let mut config = self.merged.clone();
        for user in &mut config.auth_infos {
            if let Some(exec) = user.auth_info.as_mut().and_then(|a| a.exec.as_mut()) {
                exec.interactive_mode = Some(ExecInteractiveMode::Never);
            }
        }
        config
    }

    /// Load from `$KUBECONFIG` (path-list separated like `$PATH`) or, when unset or
    /// empty, `~/.kube/config`.
    pub fn from_env() -> Result<Self> {
        let paths: Vec<PathBuf> = match std::env::var_os("KUBECONFIG") {
            Some(v) if !v.is_empty() => std::env::split_paths(&v).collect(),
            _ => home_dir()
                .map(|h| vec![h.join(".kube").join("config")])
                .unwrap_or_default(),
        };
        Self::load(&paths)
    }

    fn load_files(files: Vec<PathBuf>) -> Result<Self> {
        let mut merged = Kubeconfig::default();
        let mut sources = Vec::new();
        for path in files {
            if !path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
            let cfg = Kubeconfig::from_yaml(&text)?;
            merged = merged.merge(cfg)?;
            sources.push(path);
        }
        Ok(Self {
            merged,
            sources,
            inputs: Vec::new(),
        })
    }

    /// The files that were actually loaded, in merge order.
    pub fn sources(&self) -> &[PathBuf] {
        &self.sources
    }

    /// Name of the merged `current-context`, if any.
    pub fn current_context(&self) -> Option<&str> {
        self.merged.current_context.as_deref()
    }

    /// All contexts in merge order (first definition of a name wins).
    pub fn contexts(&self) -> Vec<ContextInfo> {
        self.merged
            .contexts
            .iter()
            .map(|nc| {
                let ctx = nc.context.as_ref();
                let cluster = ctx.map(|c| c.cluster.clone()).unwrap_or_default();
                let server = self
                    .merged
                    .clusters
                    .iter()
                    .find(|c| c.name == cluster)
                    .and_then(|c| c.cluster.as_ref())
                    .and_then(|c| c.server.clone());
                ContextInfo {
                    name: nc.name.clone(),
                    user: ctx.and_then(|c| c.user.clone()).filter(|u| !u.is_empty()),
                    namespace: ctx
                        .and_then(|c| c.namespace.clone())
                        .filter(|n| !n.is_empty()),
                    cluster,
                    server,
                }
            })
            .collect()
    }

    /// Look a context up by name.
    pub fn context(&self, name: &str) -> Option<ContextInfo> {
        self.contexts().into_iter().find(|c| c.name == name)
    }

    /// `true` when no context was found.
    pub fn is_empty(&self) -> bool {
        self.merged.contexts.is_empty()
    }

    pub(crate) fn merged(&self) -> &Kubeconfig {
        &self.merged
    }
}

fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn expand_tilde(s: &str) -> String {
    match (s.strip_prefix("~/"), home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(
        current: Option<&str>,
        ctx: &str,
        cluster: &str,
        ns: Option<&str>,
        token: &str,
    ) -> String {
        let cur = current
            .map(|c| format!("current-context: {c}\n"))
            .unwrap_or_default();
        let ns = ns
            .map(|n| format!("    namespace: {n}\n"))
            .unwrap_or_default();
        format!(
            "apiVersion: v1\nkind: Config\n{cur}\
             clusters:\n- name: {cluster}\n  cluster:\n    server: https://{cluster}.example:6443\n\
             users:\n- name: u-{ctx}\n  user:\n    token: {token}\n\
             contexts:\n- name: {ctx}\n  context:\n    cluster: {cluster}\n    user: u-{ctx}\n{ns}"
        )
    }

    #[test]
    fn merges_first_file_wins_and_hides_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.yaml");
        let b = dir.path().join("b.yaml");
        std::fs::write(&a, cfg(Some("dev"), "dev", "c1", Some("team"), "SECRET-A")).unwrap();
        std::fs::write(
            &b,
            cfg(Some("prod"), "dev", "other", None, "SECRET-B")
                + "- name: prod\n  context:\n    cluster: c2\n    user: u-dev\n",
        )
        .unwrap();
        let missing = dir.path().join("missing.yaml");
        let kc = Kubeconfigs::load(&[a.clone(), missing, b]).unwrap();
        assert_eq!(kc.sources().len(), 2);
        assert_eq!(kc.current_context(), Some("dev"));
        let ctxs = kc.contexts();
        assert_eq!(ctxs.len(), 2);
        let dev = kc.context("dev").unwrap();
        assert_eq!(dev.cluster, "c1", "first definition of a duplicate wins");
        assert_eq!(dev.namespace.as_deref(), Some("team"));
        assert_eq!(dev.user.as_deref(), Some("u-dev"));
        assert_eq!(dev.server.as_deref(), Some("https://c1.example:6443"));
        let dbg = format!("{kc:?} {ctxs:?}");
        assert!(!dbg.contains("SECRET"), "{dbg}");
    }

    #[test]
    fn expands_globs_in_sorted_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("2.yaml"), cfg(None, "two", "c2", None, "t")).unwrap();
        std::fs::write(
            dir.path().join("1.yaml"),
            cfg(Some("one"), "one", "c1", None, "t"),
        )
        .unwrap();
        std::fs::write(dir.path().join("skip.txt"), "not yaml: [").unwrap();
        let pat = dir.path().join("*.yaml");
        let kc = Kubeconfigs::load(&[pat]).unwrap();
        let names: Vec<_> = kc.contexts().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["one", "two"]);
        assert_eq!(kc.current_context(), Some("one"));
    }

    #[test]
    fn nothing_found_is_empty_not_an_error() {
        let kc = Kubeconfigs::load(&["/definitely/not/here"]).unwrap();
        assert!(kc.is_empty());
        assert!(kc.current_context().is_none());
    }

    #[test]
    fn broken_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bad.yaml");
        std::fs::write(&p, "clusters: [unterminated").unwrap();
        assert!(Kubeconfigs::load(&[p]).is_err());
    }
}
