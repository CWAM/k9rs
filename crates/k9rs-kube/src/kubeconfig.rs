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

use k9rs_core::fs::{expand_home, home_dir};
use std::fmt;
use std::path::{Path, PathBuf};

use std::hash::{DefaultHasher, Hash, Hasher};

use kube::config::{ExecInteractiveMode, Kubeconfig, KubeconfigError};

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
    /// Loaded with [`load_skipping_broken`](Self::load_skipping_broken).
    lenient: bool,
    skipped: Vec<SkippedKubeconfig>,
}

/// A kubeconfig left out because it is broken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedKubeconfig {
    /// The file.
    pub path: PathBuf,
    /// Why, naming the file.
    pub error: String,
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

#[expect(
    clippy::missing_fields_in_debug,
    reason = "the merged config holds credentials, so Debug leaves it out"
)]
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
    /// or parsed are errors. Relative paths inside a file (certificates, keys,
    /// `tokenFile`, an exec command with a separator) are relative to that
    /// file's directory, as for `kubectl`.
    pub fn load<P: AsRef<Path>>(paths_or_globs: &[P]) -> Result<Self> {
        Self::load_with(paths_or_globs, false, &[])
    }

    /// [`load`](Self::load) for a list of many files (`k9rs.kubeconfigs`): a
    /// broken one is left out and reported in [`skipped`](Self::skipped),
    /// except the primary ones, which are still errors: the first file of the
    /// list and `~/.kube/config`. Skipping those would silently change the
    /// current context.
    pub fn load_skipping_broken<P: AsRef<Path>>(paths_or_globs: &[P]) -> Result<Self> {
        Self::load_with(paths_or_globs, true, &[])
    }

    fn load_with<P: AsRef<Path>>(
        paths_or_globs: &[P],
        lenient: bool,
        required: &[PathBuf],
    ) -> Result<Self> {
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
        let mut out = Self::load_files(files, lenient, required)?;
        out.inputs = inputs;
        Ok(out)
    }

    /// Read the same paths and globs again.
    ///
    /// # Errors
    /// Like [`load`](Self::load): a file caught half-written does not parse. A
    /// list loaded with [`load_skipping_broken`](Self::load_skipping_broken)
    /// keeps skipping files that were never readable, but a file that was in use
    /// and broke is an error, so that its contexts do not vanish.
    pub fn reload(&self) -> Result<Self> {
        Self::load_with(&self.inputs, self.lenient, &self.sources)
    }

    /// The broken files left out by
    /// [`load_skipping_broken`](Self::load_skipping_broken).
    pub fn skipped(&self) -> &[SkippedKubeconfig] {
        &self.skipped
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

    /// Does the exec plugin of `context` insist on a terminal
    /// (`interactiveMode: Always`)? It would be given one even without a
    /// [`TerminalGate`](crate::TerminalGate).
    pub fn needs_terminal(&self, context: &str) -> bool {
        self.exec_mode(context) == Some(ExecInteractiveMode::Always)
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

    fn load_files(files: Vec<PathBuf>, lenient: bool, required: &[PathBuf]) -> Result<Self> {
        let default = home_dir().map(|h| h.join(".kube").join("config"));
        let mut merged = Kubeconfig::default();
        let mut sources = Vec::new();
        let mut skipped = Vec::new();
        let mut first = true;
        for path in files {
            if !path.is_file() {
                continue;
            }
            let needed = std::mem::take(&mut first)
                || default.as_ref() == Some(&path)
                || required.contains(&path);
            match read_file(&path).and_then(|cfg| {
                // `merge` consumes its receiver: keep `merged` if it refuses.
                merged.clone().merge(cfg).map_err(|e| broken(&path, &e))
            }) {
                Ok(next) => {
                    merged = next;
                    sources.push(path);
                }
                Err(e) if lenient && !needed => skipped.push(SkippedKubeconfig {
                    error: e.to_string(),
                    path,
                }),
                Err(e) => return Err(e),
            }
        }
        Ok(Self {
            merged,
            sources,
            inputs: Vec::new(),
            lenient,
            skipped,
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

/// Read one file, with the relative paths in it made relative to its directory.
fn read_file(path: &Path) -> Result<Kubeconfig> {
    let absolute = std::path::absolute(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Kubeconfig::read_from(absolute).map_err(|e| broken(path, &e))
}

/// An error naming `path`, without the quoted file lines of a parse error.
fn broken(path: &Path, error: &KubeconfigError) -> Error {
    let text = match error {
        KubeconfigError::ReadConfig(io, _) => io.to_string(),
        other => other.to_string(),
    };
    Error::KubeconfigFile {
        path: path.to_path_buf(),
        reason: text.lines().next().unwrap_or_default().to_owned(),
    }
}

fn expand_tilde(s: &str) -> String {
    expand_home(s, home_dir().as_deref())
        .to_string_lossy()
        .into_owned()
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
    fn a_missing_file_is_empty_and_a_broken_one_an_error() {
        let kc = Kubeconfigs::load(&["/definitely/not/here"]).unwrap();
        assert!(kc.is_empty());
        assert!(kc.current_context().is_none());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bad.yaml");
        std::fs::write(&p, "clusters: [unterminated").unwrap();
        assert!(Kubeconfigs::load(&[p]).is_err());
    }

    #[test]
    fn relative_paths_are_relative_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("kc.yaml");
        // A command is relative to the file only when it holds this platform's
        // separator (kube-client, like kubectl): `./bin/login` on Unix,
        // `.\bin\login` on Windows.
        let login = format!(".{0}bin{0}login", std::path::MAIN_SEPARATOR);
        std::fs::write(
            &p,
            format!(
                "apiVersion: v1\nkind: Config\n\
                 clusters:\n- name: c\n  cluster:\n    server: https://c\n    certificate-authority: ca.crt\n\
                 users:\n- name: u\n  user:\n    client-certificate: c.crt\n    client-key: c.key\n    tokenFile: t\n\
                 - name: e\n  user:\n    exec:\n      apiVersion: client.authentication.k8s.io/v1\n      command: '{login}'\n\
                 - name: bare\n  user:\n    exec:\n      apiVersion: client.authentication.k8s.io/v1\n      command: aws\n"
            ),
        )
        .unwrap();
        let kc = Kubeconfigs::load(&[p]).unwrap();
        let at = |name: &str| dir.path().join(name).display().to_string();
        let cluster = kc.merged().clusters[0].cluster.clone().unwrap();
        assert_eq!(cluster.certificate_authority, Some(at("ca.crt")));
        let user = |i: usize| kc.merged().auth_infos[i].auth_info.clone().unwrap();
        let u = user(0);
        assert_eq!(u.client_certificate, Some(at("c.crt")));
        assert_eq!(u.client_key, Some(at("c.key")));
        assert_eq!(u.token_file, Some(at("t")));
        let command = |i: usize| user(i).exec.unwrap().command.unwrap();
        assert_eq!(command(1), at(&login));
        assert_eq!(command(2), "aws", "looked up in PATH");
    }

    #[test]
    fn broken_files_are_named_and_extra_ones_skippable() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.yaml");
        std::fs::write(&good, cfg(Some("one"), "one", "c1", None, "t")).unwrap();
        let bad = dir.path().join("old.yaml");
        std::fs::write(
            &bad,
            "users:\n- name: u\n  user:\n    token: SECRET-X\n  broken: [\n",
        )
        .unwrap();

        let err = Kubeconfigs::load(&[&good, &bad]).unwrap_err().to_string();
        assert!(err.contains("old.yaml"), "{err}");

        let kc = Kubeconfigs::load_skipping_broken(&[&good, &bad]).unwrap();
        assert_eq!(kc.current_context(), Some("one"));
        assert_eq!(kc.skipped().len(), 1);
        let why = &kc.skipped()[0].error;
        assert!(why.contains("old.yaml"), "{why}");
        assert!(!why.contains("SECRET"), "{why}");
        // Still skipped on reload; a file that was in use and broke is not.
        assert_eq!(kc.reload().unwrap().skipped().len(), 1);
        std::fs::write(&good, "clusters: [").unwrap();
        assert!(kc.reload().is_err());

        // The first file of the list is the primary one.
        std::fs::write(&good, cfg(None, "one", "c1", None, "t")).unwrap();
        let err = Kubeconfigs::load_skipping_broken(&[&bad, &good]).unwrap_err();
        assert!(err.to_string().contains("old.yaml"), "{err}");
    }
}
