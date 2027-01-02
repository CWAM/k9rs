//! k9rs's own config: imported k9s-equivalent settings plus k9rs-only keys.
//!
//! Layering (lowest to highest): defaults < `config.yaml` < `K9RS_*` env < CLI.

use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::import::LOCK_FILE;
use crate::k9s::{
    Aliases, ContextConfig, ContextConfigFile, HotKeys, Jumps, K9sSettings, KeymapFile, Plugins,
    Skin, Views,
};
use crate::parse::{ConfigError, Loaded, Warning, load_file, parse_keymap, read_limited};
use crate::paths::{Env, config_dir_in, context_config_path};

/// File name of the main config inside the config dir.
pub const CONFIG_FILE: &str = "config.yaml";

/// The k9rs `config.yaml`.
///
/// The `k9s:` key holds the settings imported from (and schema-compatible with)
/// k9s; `k9rs:` holds keys that only k9rs understands. Derefs to
/// [`K9sSettings`], so `config.read_only` works.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct K9rsConfig {
    /// k9s-equivalent settings.
    pub k9s: K9sSettings,
    /// k9rs-only settings.
    pub k9rs: K9rsSection,
}

/// Compatibility alias used by other crates.
pub type Config = K9rsConfig;

impl Deref for K9rsConfig {
    type Target = K9sSettings;
    fn deref(&self) -> &K9sSettings {
        &self.k9s
    }
}

impl DerefMut for K9rsConfig {
    fn deref_mut(&mut self) -> &mut K9sSettings {
        &mut self.k9s
    }
}

/// `k9rs:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct K9rsSection {
    /// Kubeconfig paths or glob patterns, loaded live (never copied). Empty ⇒
    /// behave like kubectl (`$KUBECONFIG`, then `~/.kube/config`).
    pub kubeconfigs: Vec<String>,
    /// Also write the chosen context to kubectl's `current-context`.
    pub sync_kubectl_context: bool,
    /// UI frame rate cap.
    pub fps: u16,
    /// How often to poll metrics-server, in seconds.
    pub metrics_interval_secs: u32,
    /// Key-map preset name (`default`, `vim`, `k9s`, ...).
    pub keymap: String,
    /// Named mixed-kind views: `:<name>` lists all these kinds in one table.
    /// `workloads` exists even when not configured.
    pub views: std::collections::BTreeMap<String, Vec<String>>,
    /// Filter applied when a kind (plural resource name, e.g. `pods`) is opened.
    pub default_filters: std::collections::BTreeMap<String, String>,
    /// Start the port-forwards saved in `state.yaml` when connecting.
    pub restore_port_forwards: bool,
    /// Remember the tabs and split panes of each context and open them again.
    pub restore_tabs: bool,
    /// Log settings.
    pub logs: LogsSection,
    /// Debug-container settings.
    pub debug: DebugSection,
    /// Node shell and node debug pods.
    pub node_shell: NodeShellSection,
    /// Skins chosen by context or cluster name; the first match wins. A
    /// context's own `skin` and `--skin` come first, `ui.skin` last.
    pub skins: Vec<SkinRule>,
    /// Draw a CPU sparkline of the last metrics polls in pod tables.
    pub sparklines: bool,
    /// Let `:readonly off` lift a `readOnly: true` of the configuration (also
    /// `K9RS_ALLOW_READONLY_OVERRIDE=1`). It never lifts `--readonly`.
    #[serde(rename = "allowReadOnlyOverride")]
    pub allow_read_only_override: bool,
}

/// One entry of `k9rs.skins`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkinRule {
    /// Regular expression searched for in the context and cluster names.
    #[serde(rename = "match")]
    pub pattern: String,
    /// Skin to use: a file of `skins/`, or `system`.
    pub skin: String,
}

/// `k9rs.debug:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DebugSection {
    /// Image offered for a new debug container; empty means `busybox`'s default.
    pub image: String,
}

/// `k9rs.node_shell:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NodeShellSection {
    /// How long a node shell or node debug pod may live, in seconds; the
    /// cluster ends it after this even if k9rs is gone. `0` is the default
    /// (four hours).
    pub deadline_secs: u32,
}

impl Default for NodeShellSection {
    fn default() -> Self {
        Self {
            deadline_secs: 4 * 60 * 60,
        }
    }
}

/// `k9rs.logs:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LogsSection {
    /// Start log views with JSON records rendered in pretty form (`J` toggles).
    pub json_pretty: bool,
    /// Longest log line kept, in bytes; the rest of a longer one is discarded
    /// and the line is marked. At least 1024.
    pub max_line_bytes: usize,
}

impl Default for LogsSection {
    fn default() -> Self {
        Self {
            json_pretty: true,
            max_line_bytes: 64 * 1024,
        }
    }
}

impl Default for K9rsSection {
    fn default() -> Self {
        Self {
            kubeconfigs: Vec::new(),
            sync_kubectl_context: false,
            fps: 60,
            metrics_interval_secs: 10,
            keymap: "default".to_owned(),
            views: std::collections::BTreeMap::new(),
            default_filters: std::collections::BTreeMap::new(),
            restore_port_forwards: false,
            restore_tabs: false,
            logs: LogsSection::default(),
            debug: DebugSection::default(),
            node_shell: NodeShellSection::default(),
            skins: Vec::new(),
            sparklines: false,
            allow_read_only_override: false,
        }
    }
}

/// Overrides from the command line (parsing stays in the binary).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CliOverrides {
    /// `--readonly`.
    pub read_only: Option<bool>,
    /// `--refresh`.
    pub refresh_rate: Option<f32>,
    /// `--skin`.
    pub skin: Option<String>,
    /// `--headless`.
    pub headless: Option<bool>,
    /// `--logoless`.
    pub logoless: Option<bool>,
    /// `--crumbsless`.
    pub crumbsless: Option<bool>,
    /// `--command` default view.
    pub default_view: Option<String>,
    /// `--kubeconfig` (replaces the configured list).
    pub kubeconfigs: Option<Vec<String>>,
    /// `--fps`.
    pub fps: Option<u16>,
    /// `--keymap`.
    pub keymap: Option<String>,
}

/// Result of [`K9rsConfig::load`].
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    /// The effective config (defaults < file < env).
    pub config: K9rsConfig,
    /// Problems found (bad file, unknown keys, bad env values).
    pub warnings: Vec<Warning>,
    /// The file read, if any.
    pub path: Option<PathBuf>,
    /// No k9rs config file exists yet: offer the k9s import.
    pub first_run: bool,
}

/// Can `seconds` be the pause between two refreshes?
fn usable_rate(seconds: f32) -> bool {
    seconds.is_finite() && seconds > 0.0
}

impl K9rsConfig {
    /// Load defaults < `<config dir>/config.yaml` < `K9RS_*` env. A missing
    /// file is not an error (`first_run`); an invalid file is skipped with a
    /// warning and defaults are used. Never panics.
    pub fn load(env: &Env) -> LoadOutcome {
        let dir = config_dir_in(env);
        let mut out = Self::load_dir(dir.as_deref());
        let mut ws = out.config.apply_env(env);
        out.warnings.append(&mut ws);
        out
    }

    /// Load `<dir>/config.yaml` only (no env layer).
    pub fn load_dir(dir: Option<&Path>) -> LoadOutcome {
        let mut out = LoadOutcome {
            config: Self::default(),
            warnings: Vec::new(),
            path: None,
            first_run: true,
        };
        let Some(path) = dir.map(|d| d.join(CONFIG_FILE)) else {
            return out;
        };
        if !path.exists() {
            return out;
        }
        out.first_run = false;
        out.path = Some(path.clone());
        match load_file::<Self>(&path) {
            Ok(l) => {
                out.config = l.value;
                out.warnings = l.warnings;
                // YAML knows `.nan` and `.inf`; a pause cannot be either.
                let rate = out.config.k9s.refresh_rate;
                if !usable_rate(rate) {
                    out.config.k9s.refresh_rate = K9sSettings::default().refresh_rate;
                    out.warnings.push(Warning::new(
                        path.display().to_string(),
                        format!("ignoring invalid refreshRate {rate}"),
                    ));
                }
            }
            Err(e) => out
                .warnings
                .push(Warning::skipped(path.display().to_string(), e.summary())),
        }
        out
    }

    /// Apply `K9RS_*` environment overrides; returns warnings for bad values.
    ///
    /// Keys: `K9RS_READ_ONLY`, `K9RS_REFRESH_RATE`, `K9RS_SKIN`, `K9RS_FPS`,
    /// `K9RS_METRICS_INTERVAL_SECS`, `K9RS_KEYMAP`, `K9RS_SYNC_KUBECTL_CONTEXT`.
    pub fn apply_env(&mut self, env: &Env) -> Vec<Warning> {
        let mut warns = Vec::new();
        let mut parse = |key: &str, f: &mut dyn FnMut(&str) -> bool| {
            if let Some(v) = env.var(key).filter(|v| !f(v)) {
                warns.push(Warning::new(key, format!("ignoring invalid value {v:?}")));
            }
        };
        parse("K9RS_READ_ONLY", &mut |v| set(v, &mut self.k9s.read_only));
        parse("K9RS_REFRESH_RATE", &mut |v| {
            let rate = v.trim().parse().ok().filter(|r| usable_rate(*r));
            rate.map(|r| self.k9s.refresh_rate = r).is_some()
        });
        parse("K9RS_FPS", &mut |v| set(v, &mut self.k9rs.fps));
        parse("K9RS_METRICS_INTERVAL_SECS", &mut |v| {
            set(v, &mut self.k9rs.metrics_interval_secs)
        });
        parse("K9RS_SYNC_KUBECTL_CONTEXT", &mut |v| {
            set(v, &mut self.k9rs.sync_kubectl_context)
        });
        parse("K9RS_SKIN", &mut |v| {
            v.clone_into(&mut self.k9s.ui.skin);
            true
        });
        parse("K9RS_KEYMAP", &mut |v| {
            v.clone_into(&mut self.k9rs.keymap);
            true
        });
        // Only ever lifts the lock: unset leaves what the file says.
        let lift = env.var("K9RS_ALLOW_READONLY_OVERRIDE");
        if lift.is_some_and(|v| matches!(v, "1" | "true")) {
            self.k9rs.allow_read_only_override = true;
        }
        warns
    }

    /// The kubeconfig files to read, with kubectl's precedence: `--kubeconfig`,
    /// else `$KUBECONFIG`, else the `k9rs.kubeconfigs` setting, else (an empty
    /// answer also means this) `~/.kube/config`. `from_cli` says that the list
    /// held here came from `--kubeconfig`. An empty answer means "the
    /// environment's": `$KUBECONFIG` or the default file.
    pub fn kubeconfig_files(&self, env: &Env, from_cli: bool) -> &[String] {
        if !from_cli && env.var("KUBECONFIG").is_some() {
            return &[];
        }
        &self.k9rs.kubeconfigs
    }

    /// Apply command-line overrides (highest precedence).
    pub fn apply_cli(&mut self, cli: &CliOverrides) {
        if let Some(v) = cli.read_only {
            self.k9s.read_only = v;
        }
        if let Some(v) = cli.refresh_rate.filter(|r| usable_rate(*r)) {
            self.k9s.refresh_rate = v;
        }
        if let Some(v) = &cli.skin {
            self.k9s.ui.skin.clone_from(v);
        }
        if let Some(v) = cli.headless {
            self.k9s.ui.headless = v;
        }
        if let Some(v) = cli.logoless {
            self.k9s.ui.logoless = v;
        }
        if let Some(v) = cli.crumbsless {
            self.k9s.ui.crumbsless = v;
        }
        if let Some(v) = &cli.default_view {
            self.k9s.default_view.clone_from(v);
        }
        if let Some(v) = &cli.kubeconfigs {
            self.k9rs.kubeconfigs.clone_from(v);
        }
        if let Some(v) = cli.fps {
            self.k9rs.fps = v;
        }
        if let Some(v) = &cli.keymap {
            self.k9rs.keymap.clone_from(v);
        }
    }
}

fn set<T: std::str::FromStr>(v: &str, slot: &mut T) -> bool {
    match v.parse() {
        Ok(x) => {
            *slot = x;
            true
        }
        Err(_) => false,
    }
}

/// The user-editable companion files in a config dir.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserFiles {
    /// `aliases.yaml`.
    pub aliases: Aliases,
    /// `hotkeys.yaml`.
    pub hotkeys: HotKeys,
    /// `views.yaml`.
    pub views: Views,
    /// `plugins.yaml` merged with `plugins/*.yaml`.
    pub plugins: Plugins,
    /// `jumps.yaml`.
    pub jumps: Jumps,
    /// `keymap.yaml`.
    pub keymap: KeymapFile,
}

impl UserFiles {
    /// Load every companion file in `dir`. Missing files are fine; invalid
    /// ones are skipped with a warning.
    pub fn load(dir: &Path) -> Loaded<Self> {
        let mut warnings = Vec::new();
        let mut value = Self {
            aliases: load_opt(&dir.join("aliases.yaml"), &mut warnings),
            hotkeys: load_opt(&dir.join("hotkeys.yaml"), &mut warnings),
            views: load_opt(&dir.join("views.yaml"), &mut warnings),
            jumps: load_opt(&dir.join("jumps.yaml"), &mut warnings),
            keymap: load_keymap(&dir.join("keymap.yaml"), &mut warnings),
            plugins: load_opt(&dir.join("plugins.yaml"), &mut warnings),
        };
        if let Ok(rd) = std::fs::read_dir(dir.join("plugins")) {
            let mut files: Vec<_> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
            files.sort();
            for f in files.into_iter().filter(|f| crate::import::is_yaml(f)) {
                let p: Plugins = load_opt(&f, &mut warnings);
                for (k, v) in p.plugins {
                    let key = if k.is_empty() {
                        f.file_stem()
                            .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
                    } else {
                        k
                    };
                    value.plugins.plugins.entry(key).or_insert(v);
                }
            }
        }
        Loaded { value, warnings }
    }

    /// Lay the `aliases.yaml`, `hotkeys.yaml` and `plugins.yaml` of one
    /// context ([`crate::paths::context_dir`]) over these, as k9s does: an
    /// entry of the context replaces the global one of the same name.
    pub fn merge_context(&mut self, context_dir: &Path, warnings: &mut Vec<Warning>) {
        let aliases: Aliases = load_opt(&context_dir.join("aliases.yaml"), warnings);
        self.aliases.aliases.extend(aliases.aliases);
        let hotkeys: HotKeys = load_opt(&context_dir.join("hotkeys.yaml"), warnings);
        self.hotkeys.hot_keys.extend(hotkeys.hot_keys);
        let plugins: Plugins = load_opt(&context_dir.join("plugins.yaml"), warnings);
        self.plugins.plugins.extend(plugins.plugins);
    }
}

fn load_keymap(path: &Path, warnings: &mut Vec<Warning>) -> KeymapFile {
    if !path.exists() {
        return KeymapFile::default();
    }
    let name = path.display().to_string();
    match read_limited(path).and_then(|src| parse_keymap(&name, &src)) {
        Ok(l) => {
            warnings.extend(l.warnings);
            l.value
        }
        Err(e) => {
            warnings.push(Warning::skipped(name, e.summary()));
            KeymapFile::default()
        }
    }
}

fn load_opt<T: serde::de::DeserializeOwned + Default>(
    path: &Path,
    warnings: &mut Vec<Warning>,
) -> T {
    if !path.exists() {
        return T::default();
    }
    match load_file::<T>(path) {
        Ok(l) => {
            warnings.extend(l.warnings);
            l.value
        }
        Err(e) => {
            warnings.push(Warning::skipped(path.display().to_string(), e.summary()));
            T::default()
        }
    }
}

/// Load the per-context config of `cluster`/`context`
/// ([`crate::paths::context_config_path`]): its `k9s:` settings. `Ok(None)`
/// if there is none.
pub fn load_context_config(
    config_dir: &Path,
    cluster: &str,
    context: &str,
) -> Result<Option<ContextConfig>, ConfigError> {
    Ok(load_context_file(config_dir, cluster, context)?.map(|f| f.k9s))
}

/// The whole per-context file of `cluster`/`context`, with its `k9rs:`
/// section; `Ok(None)` if there is none. [`load_context_config`] reads
/// through this.
pub fn load_context_file(
    config_dir: &Path,
    cluster: &str,
    context: &str,
) -> Result<Option<ContextConfigFile>, ConfigError> {
    let path = context_config_path(config_dir, cluster, context);
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(load_file::<ContextConfigFile>(&path)?.value))
}

/// The one rule of read-only mode: `--readonly`, else the context's
/// `readOnly`, else the global one (as k9s).
#[must_use]
pub fn read_only_mode(cli: bool, context: Option<bool>, global: bool) -> bool {
    cli || context.unwrap_or(global)
}

/// Why the configuration forbids changes to `context` of `cluster`, if it
/// does: what a front end without the TUI's `:readonly` asks before writing.
/// Reads `config.yaml`, `K9RS_READ_ONLY` and the per-context file, and fails
/// closed: a file that cannot be read may say `readOnly: true`.
///
/// While the user has never imported a k9s configuration (there is no
/// `import.lock`), the one the first-run import would take is read too, as a
/// layer below k9rs's own: it counts where k9rs's files say nothing about
/// `readOnly`. Nothing is written.
#[must_use]
pub fn configured_read_only(env: &Env, cluster: &str, context: &str) -> Option<String> {
    let loaded = K9rsConfig::load(env);
    if let Some(w) = loaded.warnings.iter().find(|w| w.skipped) {
        return Some(unreadable(&format!("{}: {}", w.file, w.message)));
    }
    let dir = config_dir_in(env);
    let mut context_setting = match &dir {
        Some(dir) => match load_context_config(dir, cluster, context) {
            Ok(c) => c.and_then(|c| c.read_only),
            Err(e) => return Some(unreadable(&e.summary())),
        },
        None => None,
    };
    let mut global = loaded.config.read_only;
    let mut whose = "k9rs";
    if !dir.as_ref().is_some_and(|d| d.join(LOCK_FILE).exists()) {
        let k9s = match unimported_read_only(env, cluster, context) {
            Ok(k9s) => k9s,
            Err(e) => return Some(unreadable(&e)),
        };
        // What the k9rs files or the environment say wins.
        let own_global = loaded
            .path
            .as_deref()
            .and_then(|p| read_only_of(p).ok().flatten())
            .is_some()
            || env.var("K9RS_READ_ONLY").is_some();
        let before = read_only_mode(false, context_setting, global);
        context_setting = context_setting.or(k9s.context);
        if !own_global {
            global = k9s.global.unwrap_or(global);
        }
        if !before {
            whose = "k9s (never imported)";
        }
    }
    read_only_mode(false, context_setting, global)
        .then(|| format!("the {whose} configuration sets readOnly: true for context {context:?}"))
}

fn unreadable(why: &str) -> String {
    format!("a config file cannot be read ({why})")
}

/// What a k9s configuration says about `readOnly`.
#[derive(Default)]
struct ReadOnlySettings {
    global: Option<bool>,
    context: Option<bool>,
}

/// The `readOnly` settings of the k9s configuration found by the same scan as
/// the first-run import.
fn unimported_read_only(
    env: &Env,
    cluster: &str,
    context: &str,
) -> Result<ReadOnlySettings, String> {
    let found = crate::import::discover(env);
    let mut out = ReadOnlySettings::default();
    if let Some(file) = found.k9s_dir.and_then(|d| d.config_file) {
        out.global = read_only_of(&file).map_err(|e| e.summary())?;
    }
    // Compared as paths: the directory names are sanitized.
    let path_of =
        |cluster: &str, context: &str| context_config_path(Path::new(""), cluster, context);
    let wanted = path_of(cluster, context);
    if let Some(found) = found
        .contexts
        .iter()
        .find(|c| path_of(&c.cluster, &c.context) == wanted)
    {
        out.context = read_only_of(&found.path).map_err(|e| e.summary())?;
    }
    Ok(out)
}

/// `k9s.readOnly` of a main or per-context config file, if it sets it.
fn read_only_of(path: &Path) -> Result<Option<bool>, ConfigError> {
    Ok(load_file::<ContextConfigFile>(path)?.value.k9s.read_only)
}

/// Load a skin by name from `<config dir>/skins/<name>.yaml`.
pub fn load_skin(config_dir: &Path, name: &str) -> Result<Loaded<Skin>, ConfigError> {
    let name = if name.is_empty() { "stock" } else { name };
    let path = config_dir.join("skins").join(format!("{name}.yaml"));
    let l = crate::k9s::parse_skin(
        &path.display().to_string(),
        &crate::parse::read_limited(&path)?,
    )?;
    Ok(Loaded {
        value: l.value.k9s,
        warnings: l.warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Os;

    #[test]
    fn a_k9s_configuration_never_imported_can_forbid_changes() {
        let home = tempfile::tempdir().expect("home");
        let env = Env::new(Os::Linux, home.path());
        let write = |rel: &str, text: &str| {
            let path = home.path().join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        };
        let forbidden = || configured_read_only(&env, "cl:1", "ctx");
        assert_eq!(forbidden(), None);

        write(".config/k9s/config.yaml", "k9s:\n  readOnly: true\n");
        assert!(forbidden().expect("k9s global").contains("never imported"));
        // Declining the import writes a k9rs config that sets nothing.
        write(".config/k9rs/config.yaml", "k9rs: {}\n");
        assert!(forbidden().is_some());
        // k9rs's own word wins.
        write(".config/k9rs/config.yaml", "k9s:\n  readOnly: false\n");
        assert_eq!(forbidden(), None);
        std::fs::remove_file(home.path().join(".config/k9rs/config.yaml")).expect("remove");
        let k9s_context = ".local/share/k9s/clusters/cl-1/ctx/config.yaml";
        write(k9s_context, "k9s:\n  readOnly: false\n");
        assert_eq!(forbidden(), None, "the context's setting beats the global");
        write(".config/k9s/config.yaml", "k9s:\n  readOnly: false\n");
        write(k9s_context, "k9s:\n  readOnly: true\n");
        assert!(forbidden().is_some(), "k9s context");
        write(k9s_context, "k9s: [\n");
        assert!(forbidden().expect("broken").contains("cannot be read"));
        // Once imported, k9s's files are no longer consulted.
        write(".config/k9rs/import.lock", "");
        assert_eq!(forbidden(), None);
        assert!(
            !home.path().join(".config/k9rs/config.yaml").exists(),
            "nothing written"
        );
    }

    #[test]
    fn a_refresh_rate_that_is_no_duration_is_ignored() {
        for rate in [".nan", ".inf", "-.inf", "-1", "0"] {
            let dir = tempfile::tempdir().expect("dir");
            let file = dir.path().join(CONFIG_FILE);
            std::fs::write(&file, format!("k9s:\n  refreshRate: {rate}\n")).expect("write");
            let out = K9rsConfig::load_dir(Some(dir.path()));
            assert!(
                (out.config.k9s.refresh_rate - 2.0).abs() < f32::EPSILON,
                "{rate}"
            );
            let warned = |w: &Warning| w.message.contains("refreshRate");
            assert!(
                out.warnings.iter().any(warned),
                "{rate}: {:?}",
                out.warnings
            );
        }
        let mut config = K9rsConfig::default();
        config.apply_cli(&CliOverrides {
            refresh_rate: Some(f32::NAN),
            ..CliOverrides::default()
        });
        assert!((config.k9s.refresh_rate - 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn the_environment_can_allow_lifting_read_only() {
        let env = Env::new(crate::paths::Os::Linux, "/home/u");
        for (value, allowed) in [("1", true), ("true", true), ("0", false)] {
            let env = env.clone().with_var("K9RS_ALLOW_READONLY_OVERRIDE", value);
            let mut config = K9rsConfig::default();
            config.apply_env(&env);
            assert_eq!(config.k9rs.allow_read_only_override, allowed, "{value}");
        }
    }

    #[test]
    fn a_context_file_may_switch_on_tls_workarounds() {
        let dir = tempfile::tempdir().expect("dir");
        assert_eq!(load_context_file(dir.path(), "c", "x").expect("none"), None);
        let path = context_config_path(dir.path(), "c", "x");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "k9s:\n  skin: dark\n").expect("write");
        let file = load_context_file(dir.path(), "c", "x")
            .expect("read")
            .expect("file");
        assert_eq!(file.k9rs, crate::k9s::ContextK9rs::default(), "all off");
        std::fs::write(
            &path,
            "k9s:\n  skin: dark\nk9rs:\n  tls:\n    no_tls_resumption: true\n",
        )
        .expect("write");
        let file = load_context_file(dir.path(), "c", "x")
            .expect("read")
            .expect("file");
        assert!(file.k9rs.tls.no_tls_resumption);
        assert!(!file.k9rs.tls.allow_v1_client_cert && !file.k9rs.tls.trust_exact_server_cert);
        assert_eq!(file.k9s.skin, "dark");
        let k9s = load_context_config(dir.path(), "c", "x").expect("read");
        assert_eq!(k9s.expect("file").skin, "dark");
        // Written back, a file without the section stays k9s's format.
        let plain = serde_saphyr::to_string(&ContextConfigFile::default()).expect("yaml");
        assert!(!plain.contains("k9rs"), "{plain}");
    }

    #[test]
    fn a_broken_file_is_marked_as_left_out() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join(CONFIG_FILE), "k9s: [").expect("write");
        let out = K9rsConfig::load_dir(Some(dir.path()));
        assert!(out.warnings.iter().any(|w| w.skipped), "{:?}", out.warnings);
        assert!(!Warning::new("f", "unknown field").skipped);
    }
}
