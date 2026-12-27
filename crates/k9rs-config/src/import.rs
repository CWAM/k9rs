//! First-run discovery and import of k9s config and kubeconfigs (ADR-0005).
//!
//! Flow: [`discover`] → [`plan_import`] (what the preview screen shows) →
//! [`apply_import`] (writes only inside the k9rs config/state dirs, plus
//! `import.lock`). [`diff_since_lock`] powers `import --update`.
//!
//! Kubeconfigs are *referenced*, never copied, and are only inspected for
//! `kind`/`apiVersion`; no credentials are retained.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use k9rs_core::fs::write_atomic;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::k9rs::{CONFIG_FILE, K9rsConfig, K9rsSection};
use crate::k9s::{Aliases, ContextConfigFile, HotKeys, Jumps, K9sFile, Plugins, Views};
use crate::parse::{ConfigError, Warning, parse_str, read_limited};
use crate::paths::context_config_path;
use crate::paths::{Env, Os, config_dir_in, state_dir_in};
use crate::state::{ContextState, StateFile};

/// Name of the lock file inside the k9rs config dir.
pub const LOCK_FILE: &str = "import.lock";

/// Is `p` a `.yaml`/`.yml` file name?
pub fn is_yaml(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()), Some("yaml" | "yml"))
}

// ---------------------------------------------------------------- discovery

/// A k9s config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct K9sDir {
    /// Directory.
    pub path: PathBuf,
    /// The legacy `~/.k9s` layout.
    pub legacy: bool,
    /// Main config file (`config.yaml`, or `config.yml` in legacy dirs).
    pub config_file: Option<PathBuf>,
}

/// A per-context config found under a `clusters/` dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextSource {
    /// Cluster directory name.
    pub cluster: String,
    /// Context directory name.
    pub context: String,
    /// `config.yaml` path.
    pub path: PathBuf,
}

/// How a kubeconfig was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KubeconfigVia {
    /// Listed in `$KUBECONFIG`.
    EnvVar,
    /// `~/.kube/config`.
    Default,
    /// Another file in `~/.kube/`.
    KubeDir,
}

/// A kubeconfig file (only its path is kept).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubeconfigSource {
    /// Path.
    pub path: PathBuf,
    /// Where it came from.
    pub via: KubeconfigVia,
}

/// Everything the scan found.
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    /// The k9s config dir that would be imported (first match in k9s's own order).
    pub k9s_dir: Option<K9sDir>,
    /// Further k9s dirs that exist but are not imported.
    pub other_k9s_dirs: Vec<K9sDir>,
    /// Per-context configs.
    pub contexts: Vec<ContextSource>,
    /// Kubeconfig files.
    pub kubeconfigs: Vec<KubeconfigSource>,
    /// Destination k9rs config dir.
    pub dest_config_dir: Option<PathBuf>,
    /// Destination k9rs state dir.
    pub dest_state_dir: Option<PathBuf>,
    /// `$HOME`, used to abbreviate recorded paths as `~/…`.
    pub home: Option<PathBuf>,
    /// Scan problems.
    pub warnings: Vec<Warning>,
}

impl Discovery {
    /// Nothing worth importing was found.
    pub fn is_empty(&self) -> bool {
        self.k9s_dir.is_none() && self.contexts.is_empty() && self.kubeconfigs.is_empty()
    }
}

/// Scan `env` for k9s config, per-context state and kubeconfigs. Read-only.
pub fn discover(env: &Env) -> Discovery {
    let mut d = Discovery {
        dest_config_dir: config_dir_in(env),
        dest_state_dir: state_dir_in(env),
        home: env.home.clone(),
        ..Discovery::default()
    };

    // k9s config dirs, in k9s's resolution order.
    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(p) = env.var("K9S_CONFIG_DIR") {
        candidates.push((PathBuf::from(p), false));
    }
    if let Some(p) = env.xdg_config_home() {
        candidates.push((p.join("k9s"), false));
    }
    if let Some(p) = env.home_join(".k9s") {
        candidates.push((p, true));
    }
    let mut seen = BTreeSet::new();
    for (path, legacy) in candidates {
        if !path.is_dir() || !seen.insert(path.clone()) {
            continue;
        }
        let config_file = ["config.yaml", "config.yml"]
            .iter()
            .map(|n| path.join(n))
            .find(|p| p.is_file());
        let dir = K9sDir {
            path,
            legacy,
            config_file,
        };
        if !dir_has_content(&dir) {
            continue;
        }
        if d.k9s_dir.is_none() {
            d.k9s_dir = Some(dir);
        } else {
            d.other_k9s_dirs.push(dir);
        }
    }
    if let Some(first) = &d.k9s_dir {
        for o in &d.other_k9s_dirs {
            d.warnings.push(Warning::new(
                o.path.display().to_string(),
                format!(
                    "another k9s config dir exists; importing from {}",
                    first.path.display()
                ),
            ));
        }
    }

    // Per-context dirs: <config>/clusters and <data>/k9s/clusters.
    let mut cluster_roots: Vec<PathBuf> = Vec::new();
    for dir in d.k9s_dir.iter().chain(&d.other_k9s_dirs) {
        cluster_roots.push(dir.path.join("clusters"));
    }
    if let Some(p) = env.xdg_data_home() {
        cluster_roots.push(p.join("k9s").join("clusters"));
    }
    let mut seen = BTreeSet::new();
    for root in cluster_roots {
        if seen.insert(root.clone()) {
            scan_clusters(&root, &mut d.contexts);
        }
    }
    let mut seen = BTreeSet::new();
    d.contexts
        .retain(|c| seen.insert((c.cluster.clone(), c.context.clone())));

    scan_kubeconfigs(env, &mut d);
    d
}

fn dir_has_content(d: &K9sDir) -> bool {
    d.config_file.is_some()
        || [
            "aliases.yaml",
            "hotkeys.yaml",
            "views.yaml",
            "plugins.yaml",
            "jumps.yaml",
        ]
        .iter()
        .any(|n| d.path.join(n).is_file())
        || d.path.join("skins").is_dir()
        || d.path.join("plugins").is_dir()
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

fn scan_clusters(root: &Path, out: &mut Vec<ContextSource>) {
    for cluster in sorted_entries(root).into_iter().filter(|p| p.is_dir()) {
        for ctx in sorted_entries(&cluster).into_iter().filter(|p| p.is_dir()) {
            let path = ctx.join("config.yaml");
            if path.is_file() {
                out.push(ContextSource {
                    cluster: file_name(&cluster),
                    context: file_name(&ctx),
                    path,
                });
            }
        }
    }
}

/// Does `path` look like a kubeconfig? Reads only `kind` and `apiVersion`.
pub fn is_kubeconfig(path: &Path) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Head {
        kind: Option<String>,
        api_version: Option<String>,
    }
    // Kubeconfigs are small; refuse anything big rather than slurping it.
    if std::fs::metadata(path).map_or(true, |m| !m.is_file() || m.len() > 2 * 1024 * 1024) {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    match serde_saphyr::from_str::<Head>(&text) {
        Ok(h) => {
            h.kind.as_deref() == Some("Config")
                && h.api_version.as_deref().is_none_or(|v| v == "v1")
        }
        Err(_) => false,
    }
}

fn scan_kubeconfigs(env: &Env, d: &mut Discovery) {
    let mut seen = BTreeSet::new();
    let mut add = |d: &mut Discovery, path: PathBuf, via: KubeconfigVia| {
        if seen.insert(path.clone()) {
            d.kubeconfigs.push(KubeconfigSource { path, via });
        }
    };
    if let Some(v) = env.var("KUBECONFIG") {
        let sep = if env.os == Os::Windows { ';' } else { ':' };
        for p in v.split(sep).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(p);
            if !p.exists() {
                continue;
            }
            if is_kubeconfig(&p) {
                add(d, p, KubeconfigVia::EnvVar);
            } else {
                d.warnings.push(Warning::new(
                    p.display().to_string(),
                    "listed in $KUBECONFIG but is not a kubeconfig (kind: Config); ignored",
                ));
            }
        }
    }
    let Some(kube) = env.home_join(".kube") else {
        return;
    };
    let default = kube.join("config");
    if default.is_file() && is_kubeconfig(&default) {
        add(d, default, KubeconfigVia::Default);
    }
    for p in sorted_entries(&kube).into_iter().filter(|p| p.is_file()) {
        let name = file_name(&p);
        if (is_yaml(&p) || name.starts_with("config")) && is_kubeconfig(&p) {
            add(d, p, KubeconfigVia::KubeDir);
        }
    }
}

// --------------------------------------------------------------------- plan

/// What an import item is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
    /// k9s `config.yaml` → the `k9s:` section of k9rs's `config.yaml`.
    Settings,
    /// A skin file.
    Skin(String),
    /// `aliases.yaml`.
    Aliases,
    /// `hotkeys.yaml`.
    Hotkeys,
    /// `views.yaml`.
    Views,
    /// `plugins.yaml`.
    Plugins,
    /// A snippet from `plugins/`.
    PluginSnippet(String),
    /// `jumps.yaml`.
    Jumps,
    /// Per-context preferences.
    Context {
        /// Cluster dir name.
        cluster: String,
        /// Context dir name.
        context: String,
    },
    /// A kubeconfig, recorded by path.
    Kubeconfig,
}

impl ItemKind {
    fn label(&self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Skin(_) => "skin",
            Self::Aliases => "aliases",
            Self::Hotkeys => "hotkeys",
            Self::Views => "views",
            Self::Plugins => "plugins",
            Self::PluginSnippet(_) => "plugin-snippet",
            Self::Jumps => "jumps",
            Self::Context { .. } => "context",
            Self::Kubeconfig => "kubeconfig",
        }
    }
}

/// What applying an item will do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Destination does not exist yet.
    Create,
    /// Destination exists and differs; it will be replaced (for settings: only the `k9s:` section).
    Overwrite,
    /// Destination already has identical content.
    Unchanged,
    /// Path recorded in `k9rs.kubeconfigs`; nothing is copied.
    Reference,
    /// Cannot be imported.
    Skip(String),
}

/// One line of the import preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    /// What it is.
    pub kind: ItemKind,
    /// Source file.
    pub source: PathBuf,
    /// Destination (for kubeconfigs: the k9rs `config.yaml` that records the path).
    pub dest: PathBuf,
    /// What will happen.
    pub action: Action,
    /// Problems (unknown fields, parse errors …).
    pub warnings: Vec<String>,
}

impl ImportItem {
    /// Can this item be selected?
    pub fn importable(&self) -> bool {
        !matches!(self.action, Action::Skip(_))
    }
}

/// The result of [`plan_import`].
#[derive(Debug, Clone, Default)]
pub struct ImportPlan {
    /// Destination config dir.
    pub dest_config_dir: PathBuf,
    /// Destination state dir.
    pub dest_state_dir: Option<PathBuf>,
    /// `$HOME` for path abbreviation.
    pub home: Option<PathBuf>,
    /// Items, in display order.
    pub items: Vec<ImportItem>,
    /// Plan-level warnings (carried over from discovery).
    pub warnings: Vec<Warning>,
}

impl ImportPlan {
    /// Indices of the preview's default checkboxes: every importable item that
    /// would change something. Kubeconfigs are not ticked: listing files in
    /// `k9rs.kubeconfigs` replaces `~/.kube/config`, so it is the user's call.
    pub fn default_selection(&self) -> BTreeSet<usize> {
        self.items
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.importable() && i.action != Action::Unchanged && i.kind != ItemKind::Kubeconfig
            })
            .map(|(n, _)| n)
            .collect()
    }
}

/// Validate `bytes` as the file kind implied by `kind`.
fn validate(kind: &ItemKind, name: &str, text: &str) -> Result<Vec<Warning>, ConfigError> {
    match kind {
        ItemKind::Settings => parse_str::<K9sFile>(name, text).map(|l| l.warnings),
        ItemKind::Skin(_) => crate::k9s::parse_skin(name, text).map(|l| l.warnings),
        ItemKind::Aliases => parse_str::<Aliases>(name, text).map(|l| l.warnings),
        ItemKind::Hotkeys => parse_str::<HotKeys>(name, text).map(|l| l.warnings),
        ItemKind::Views => parse_str::<Views>(name, text).map(|l| l.warnings),
        ItemKind::Plugins | ItemKind::PluginSnippet(_) => {
            parse_str::<Plugins>(name, text).map(|l| l.warnings)
        }
        ItemKind::Jumps => parse_str::<Jumps>(name, text).map(|l| l.warnings),
        ItemKind::Context { .. } => parse_str::<ContextConfigFile>(name, text).map(|l| l.warnings),
        ItemKind::Kubeconfig => Ok(Vec::new()),
    }
}

/// Keep only path-safe file-name characters (`/`, `\`, `..` never survive).
fn safe_name(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | '+') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_owned();
    if cleaned.is_empty() {
        "_".to_owned()
    } else {
        cleaned
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one pass over every kind of source file, read top to bottom"
)]
/// Build the import preview. Reads and validates every source file but writes nothing.
pub fn plan_import(d: &Discovery) -> ImportPlan {
    let dest = d
        .dest_config_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("k9rs-config"));
    let mut plan = ImportPlan {
        dest_config_dir: dest.clone(),
        dest_state_dir: d.dest_state_dir.clone(),
        home: d.home.clone(),
        items: Vec::new(),
        warnings: d.warnings.clone(),
    };
    let mut push = |kind: ItemKind, source: PathBuf, dest_path: PathBuf, verbatim: bool| {
        let mut item = ImportItem {
            kind,
            source,
            dest: dest_path,
            action: Action::Create,
            warnings: Vec::new(),
        };
        match read_limited(&item.source) {
            Err(e) => item.action = Action::Skip(e.to_string()),
            Ok(text) => match validate(&item.kind, &item.source.display().to_string(), &text) {
                Err(e) => item.action = Action::Skip(e.summary()),
                Ok(ws) => {
                    item.warnings = ws.iter().map(ToString::to_string).collect();
                    match std::fs::read_to_string(&item.dest) {
                        Ok(existing) if verbatim && existing == text => {
                            item.action = Action::Unchanged;
                        }
                        Ok(_) => item.action = Action::Overwrite,
                        Err(_) => {}
                    }
                }
            },
        }
        plan.items.push(item);
    };

    if let Some(k) = &d.k9s_dir {
        if let Some(cfg) = &k.config_file {
            push(
                ItemKind::Settings,
                cfg.clone(),
                dest.join(CONFIG_FILE),
                false,
            );
        }
        for (name, kind) in [
            ("aliases.yaml", ItemKind::Aliases),
            ("hotkeys.yaml", ItemKind::Hotkeys),
            ("views.yaml", ItemKind::Views),
            ("plugins.yaml", ItemKind::Plugins),
            ("jumps.yaml", ItemKind::Jumps),
        ] {
            let src = k.path.join(name);
            if src.is_file() {
                push(kind, src, dest.join(name), true);
            }
        }
        for f in sorted_entries(&k.path.join("plugins"))
            .into_iter()
            .filter(|f| f.is_file() && is_yaml(f))
        {
            let n = safe_name(&file_name(&f));
            push(
                ItemKind::PluginSnippet(n.clone()),
                f,
                dest.join("plugins").join(n),
                true,
            );
        }
        for f in sorted_entries(&k.path.join("skins"))
            .into_iter()
            .filter(|f| f.is_file() && is_yaml(f))
        {
            let n = safe_name(&file_name(&f));
            push(
                ItemKind::Skin(n.clone()),
                f,
                dest.join("skins").join(n),
                true,
            );
        }
    }
    for c in &d.contexts {
        let dp = context_config_path(&dest, &c.cluster, &c.context);
        push(
            ItemKind::Context {
                cluster: c.cluster.clone(),
                context: c.context.clone(),
            },
            c.path.clone(),
            dp.clone(),
            false,
        );
        for (name, kind) in [
            ("aliases.yaml", ItemKind::Aliases),
            ("hotkeys.yaml", ItemKind::Hotkeys),
            ("plugins.yaml", ItemKind::Plugins),
        ] {
            let src = c.path.with_file_name(name);
            if src.is_file() {
                push(kind, src, dp.with_file_name(name), true);
            }
        }
    }
    // The order becomes the merge order, where the first `current-context` wins:
    // `~/.kube/config` first, as for kubectl, and `$KUBECONFIG` files last.
    let default = d.home.as_ref().map(|h| h.join(".kube").join("config"));
    let mut kubeconfigs: Vec<&KubeconfigSource> = d.kubeconfigs.iter().collect();
    kubeconfigs.sort_by_key(|k| match k.via {
        _ if default.as_ref() == Some(&k.path) => 0,
        KubeconfigVia::Default => 0,
        KubeconfigVia::KubeDir => 1,
        KubeconfigVia::EnvVar => 2,
    });
    for k in kubeconfigs {
        plan.items.push(ImportItem {
            kind: ItemKind::Kubeconfig,
            source: k.path.clone(),
            dest: dest.join(CONFIG_FILE),
            action: Action::Reference,
            warnings: Vec::new(),
        });
    }
    plan
}

/// Record that the first-run import was declined, so that it is not offered at
/// every start: write a `config.yaml` that sets nothing, unless one exists.
///
/// # Errors
/// The file cannot be written.
pub fn mark_skipped(config_dir: &Path) -> std::io::Result<()> {
    let path = config_dir.join(CONFIG_FILE);
    if path.exists() {
        return Ok(());
    }
    write_atomic(
        &path,
        b"# k9rs settings. The k9s import was skipped; `k9rs config import` runs it.\nk9rs: {}\n",
        None,
    )
}

// -------------------------------------------------------------------- apply

/// Which plan items to apply.
pub type Selection = BTreeSet<usize>;

/// One applied item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Index into [`ImportPlan::items`].
    pub index: usize,
    /// File written (or `config.yaml` for kubeconfig references).
    pub dest: PathBuf,
}

/// Outcome of [`apply_import`].
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Items written.
    pub applied: Vec<Applied>,
    /// Items not applied, with the reason.
    pub skipped: Vec<(usize, String)>,
    /// Items that failed; the rest were still imported.
    pub failed: Vec<(usize, String)>,
    /// Extra warnings.
    pub warnings: Vec<Warning>,
    /// The lock file written, if any.
    pub lock_path: Option<PathBuf>,
    /// Copies of the files that were overwritten.
    pub backups: Vec<PathBuf>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(71);
    s.push_str("sha256:");
    for b in digest {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// `import.lock`: what was imported from where, and when.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ImportLock {
    /// Lock format version.
    pub version: u32,
    /// k9s commit the importer is pinned to.
    pub compat_commit: String,
    /// k9s version that wrote the sources, when determinable (k9s does not
    /// record it in its config, so this is usually absent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub k9s_version: Option<String>,
    /// Layout of the k9s dir: `xdg` or `legacy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub k9s_layout: Option<String>,
    /// Seconds since the Unix epoch of the last import.
    pub imported_at_unix: u64,
    /// One entry per imported source.
    pub entries: Vec<LockEntry>,
}

/// One imported source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LockEntry {
    /// Source path.
    pub source: String,
    /// Item kind label.
    pub kind: String,
    /// Destination path.
    pub dest: String,
    /// `sha256:<hex>` of the source bytes; absent for kubeconfigs (never read).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

impl ImportLock {
    /// Load `<config_dir>/import.lock`; `Ok(None)` if absent.
    pub fn load(config_dir: &Path) -> Result<Option<Self>, ConfigError> {
        let p = config_dir.join(LOCK_FILE);
        if !p.exists() {
            return Ok(None);
        }
        crate::parse::load_file::<Self>(&p).map(|l| Some(l.value))
    }
}

/// Write `bytes` to `path`. A file that is there and differs is copied aside
/// first (`<name>.bak`, `.bak.1`, …) and the copy added to `backups`.
fn write_file(
    path: &Path,
    bytes: &[u8],
    roots: &[&Path],
    backups: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if !roots.iter().any(|r| path.starts_with(r))
        || path.components().any(|c| c.as_os_str() == "..")
    {
        return Err(format!(
            "refusing to write outside k9rs dirs: {}",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    match std::fs::read(path) {
        Ok(old) if old == bytes => return Ok(()),
        Ok(_) => backups.push(back_up(path)?),
        Err(_) => {}
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn back_up(path: &Path) -> Result<PathBuf, String> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".bak");
    let mut to = path.with_file_name(&name);
    let mut n = 0;
    while to.exists() {
        n += 1;
        let mut numbered = name.clone();
        numbered.push(format!(".{n}"));
        to = path.with_file_name(numbered);
    }
    std::fs::copy(path, &to).map_err(|e| format!("cannot back up {}: {e}", path.display()))?;
    Ok(to)
}

/// `~/` and the rest of the path with `/` between its parts on every platform
/// (Windows takes `/` too), so a config file does not mix `~/` and `\`.
fn abbreviate(p: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rel) => {
            let parts: Vec<_> = rel.iter().map(|c| c.to_string_lossy()).collect();
            format!("~/{}", parts.join("/"))
        }
        None => p.display().to_string(),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one pass over the selected items, read top to bottom"
)]
/// Apply the selected items. Items that fail are reported and the rest still
/// import. Writes only under the plan's destination dirs; never touches k9s
/// files or kubeconfigs. Re-reads each source at apply time, so the hash in
/// `import.lock` always matches the content that was imported.
pub fn apply_import(plan: &ImportPlan, selected: &Selection) -> ImportReport {
    let mut report = ImportReport::default();
    let cfg_root = plan.dest_config_dir.as_path();
    let mut roots: Vec<&Path> = vec![cfg_root];
    if let Some(s) = &plan.dest_state_dir {
        roots.push(s);
    }
    let mut lock = ImportLock::load(cfg_root)
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut new_entries: Vec<LockEntry> = Vec::new();

    let mut settings: Option<K9sFile> = None;
    let mut kubeconfigs: Vec<String> = Vec::new();
    let mut state = StateFile::default();
    let mut state_dirty = false;

    for (i, item) in plan.items.iter().enumerate() {
        if !selected.contains(&i) {
            continue;
        }
        if let Action::Skip(why) = &item.action {
            report.skipped.push((i, why.clone()));
            continue;
        }
        let name = item.source.display().to_string();
        let mut entry = LockEntry {
            source: name.clone(),
            kind: item.kind.label().to_owned(),
            dest: item.dest.display().to_string(),
            hash: None,
        };
        if item.kind == ItemKind::Kubeconfig {
            kubeconfigs.push(abbreviate(&item.source, plan.home.as_deref()));
            new_entries.push(entry);
            report.applied.push(Applied {
                index: i,
                dest: item.dest.clone(),
            });
            continue;
        }
        let text = match read_limited(&item.source) {
            Ok(t) => t,
            Err(e) => {
                report.failed.push((i, e.to_string()));
                continue;
            }
        };
        if let Err(e) = validate(&item.kind, &name, &text) {
            report.failed.push((i, e.summary()));
            continue;
        }
        entry.hash = Some(sha256_hex(text.as_bytes()));
        let result: Result<(), String> = match &item.kind {
            ItemKind::Settings => parse_str::<K9sFile>(&name, &text)
                .map(|l| settings = Some(l.value))
                .map_err(|e| e.summary()),
            ItemKind::Context { cluster, context } => parse_str::<ContextConfigFile>(&name, &text)
                .map_err(|e| e.summary())
                .and_then(|l| {
                    let mut c = l.value;
                    let st = ContextState {
                        namespace: std::mem::take(&mut c.k9s.namespace.active),
                        view: std::mem::take(&mut c.k9s.view.active),
                        ..ContextState::default()
                    };
                    if !st.namespace.is_empty() || !st.view.is_empty() {
                        state.contexts.insert(format!("{cluster}/{context}"), st);
                        state_dirty = true;
                    }
                    let out = serde_saphyr::to_string(&c).map_err(|e| e.to_string())?;
                    write_file(&item.dest, out.as_bytes(), &roots, &mut report.backups)
                }),
            _ => write_file(&item.dest, text.as_bytes(), &roots, &mut report.backups),
        };
        match result {
            Ok(()) => {
                new_entries.push(entry);
                report.applied.push(Applied {
                    index: i,
                    dest: item.dest.clone(),
                });
            }
            Err(e) => report.failed.push((i, e)),
        }
    }

    // config.yaml: replace the k9s section, add kubeconfig references; keep the rest.
    if settings.is_some() || !kubeconfigs.is_empty() {
        let path = cfg_root.join(CONFIG_FILE);
        let existing = if path.exists() {
            crate::parse::load_file::<K9rsConfig>(&path).map(|l| l.value)
        } else {
            Ok(K9rsConfig::default())
        };
        match existing {
            Err(e) => {
                let msg = format!(
                    "not overwriting invalid {}: {}",
                    path.display(),
                    e.summary()
                );
                for a in report
                    .applied
                    .iter()
                    .filter(|a| a.dest == path)
                    .map(|a| a.index)
                    .collect::<Vec<_>>()
                {
                    report.failed.push((a, msg.clone()));
                }
                report.applied.retain(|a| a.dest != path);
                new_entries.retain(|e| e.dest != path.display().to_string());
            }
            Ok(mut cfg) => {
                if let Some(s) = settings {
                    cfg.k9s = s.k9s;
                }
                merge_kubeconfigs(&mut cfg.k9rs, kubeconfigs);
                let body = serde_saphyr::to_string(&cfg).map_err(|e| e.to_string());
                let res = body.and_then(|b| {
                    write_file(
                        &path,
                        format!("# Written by `k9rs config import`.\n{b}").as_bytes(),
                        &roots,
                        &mut report.backups,
                    )
                });
                if let Err(e) = res {
                    for a in report.applied.iter().filter(|a| a.dest == path) {
                        report.failed.push((a.index, e.clone()));
                    }
                    report.applied.retain(|a| a.dest != path);
                    new_entries.retain(|e| e.dest != path.display().to_string());
                }
            }
        }
    }

    if let Some(dir) = plan.dest_state_dir.as_ref().filter(|_| state_dirty) {
        let sp = dir.join(crate::state::STATE_FILE);
        // Never clobber state the user already has: only fill what is empty.
        let merged = StateFile::update(&sp, |st| {
            for (k, v) in state.contexts {
                let have = st.contexts.entry(k).or_default();
                if have.namespace.is_empty() {
                    have.namespace = v.namespace;
                }
                if have.view.is_empty() {
                    have.view = v.view;
                }
            }
        });
        if let Err(e) = merged {
            report
                .warnings
                .push(Warning::new(sp.display().to_string(), e.to_string()));
        }
    }

    if !new_entries.is_empty() {
        lock.version = 1;
        crate::k9s::K9S_COMPAT_COMMIT.clone_into(&mut lock.compat_commit);
        lock.imported_at_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        // TODO(phase-2): detect the k9s version (not stored in k9s config).
        lock.k9s_layout = plan_layout(plan);
        for e in new_entries {
            lock.entries
                .retain(|x| !(x.source == e.source && x.kind == e.kind));
            lock.entries.push(e);
        }
        let lp = cfg_root.join(LOCK_FILE);
        match serde_saphyr::to_string(&lock)
            .map_err(|e| e.to_string())
            .and_then(|b| {
                // k9rs's own bookkeeping: not worth a backup.
                write_atomic(&lp, b.as_bytes(), None).map_err(|e| e.to_string())
            }) {
            Ok(()) => report.lock_path = Some(lp),
            Err(e) => report
                .warnings
                .push(Warning::new(lp.display().to_string(), e)),
        }
    }
    report
}

fn plan_layout(plan: &ImportPlan) -> Option<String> {
    let legacy = plan.items.iter().any(|i| {
        i.kind == ItemKind::Settings && i.source.components().any(|c| c.as_os_str() == ".k9s")
    });
    plan.items
        .iter()
        .any(|i| i.kind == ItemKind::Settings)
        .then(|| if legacy { "legacy" } else { "xdg" }.to_owned())
}

fn merge_kubeconfigs(section: &mut K9rsSection, new: Vec<String>) {
    for k in new {
        if !section.kubeconfigs.contains(&k) {
            section.kubeconfigs.push(k);
        }
    }
}

// ------------------------------------------------------------------- update

/// How a source changed since the last import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Content differs from the locked hash.
    Changed,
    /// The source no longer exists.
    Removed,
    /// A new importable source appeared.
    Added,
}

/// One difference reported by [`diff_since_lock`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceChange {
    /// Source path.
    pub source: PathBuf,
    /// Item kind label (`skin`, `views`, …).
    pub kind: String,
    /// What happened.
    pub change: ChangeKind,
}

/// What `import --update` applies: the default selection, less the sources that
/// are still what `lock` recorded. Their files may have been edited since, and
/// stay as they are.
pub fn update_selection(plan: &ImportPlan, lock: Option<&ImportLock>) -> Selection {
    let mut selected = plan.default_selection();
    let Some(lock) = lock else {
        return selected;
    };
    selected.retain(|i| {
        let item = &plan.items[*i];
        let source = item.source.to_string_lossy();
        let locked = lock
            .entries
            .iter()
            .find(|e| e.source == source && e.kind == item.kind.label());
        match locked.and_then(|e| e.hash.as_deref()) {
            Some(hash) => {
                std::fs::read(&item.source).map_or(true, |bytes| sha256_hex(&bytes) != hash)
            }
            None => true,
        }
    });
    selected
}

/// Compare the current k9s sources with what `lock` recorded (`import --update`).
pub fn diff_since_lock(lock: &ImportLock, d: &Discovery) -> Vec<SourceChange> {
    let mut out = Vec::new();
    for e in &lock.entries {
        let p = PathBuf::from(&e.source);
        let change = match (&e.hash, std::fs::read(&p)) {
            (_, Err(_)) if !p.exists() => Some(ChangeKind::Removed),
            (Some(h), Ok(bytes)) if &sha256_hex(&bytes) != h => Some(ChangeKind::Changed),
            _ => None,
        };
        if let Some(change) = change {
            out.push(SourceChange {
                source: p,
                kind: e.kind.clone(),
                change,
            });
        }
    }
    let known: BTreeSet<&str> = lock.entries.iter().map(|e| e.source.as_str()).collect();
    for item in plan_import(d).items {
        if item.importable() && !known.contains(item.source.to_string_lossy().as_ref()) {
            out.push(SourceChange {
                kind: item.kind.label().to_owned(),
                source: item.source,
                change: ChangeKind::Added,
            });
        }
    }
    out
}
