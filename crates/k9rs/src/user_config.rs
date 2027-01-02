//! What the user's config files say, for the parts of k9rs that need more than
//! the parsed value: the companion files (global and per context), per-context
//! settings and their validation.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use k9rs_config::k9s::{Jump, Plugins, ViewSetting};
use k9rs_config::{UserFiles, load_context_config, load_context_file, paths};
use k9rs_core::Gvr;
use k9rs_kube::{ConnectOptions, Kubeconfigs};
use k9rs_plugin::{ALL_SCOPE, PluginSet, PluginWarning};
use k9rs_resources::{ColumnType, Registry, UserColumns};

use crate::config_errors::Problem;
use crate::hotkeys::Hotkeys;
use crate::keys::Keys;

/// The initial sort of a view (`views.yaml` `sortColumn`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    /// Column header.
    pub column: String,
    /// `asc` as written; for ages, youngest first, as k9s sorts them.
    pub ascending: bool,
}

/// Everything read from the companion files.
#[derive(Debug, Clone)]
pub struct UserSettings {
    /// `aliases.yaml`: alias → resource.
    pub aliases: BTreeMap<String, String>,
    /// The built-in descriptors with the columns of `views.yaml`.
    pub registry: Registry,
    /// `views.yaml` sort columns.
    pub sorts: BTreeMap<Gvr, Sort>,
    /// `hotkeys.yaml`.
    pub hotkeys: Arc<Hotkeys>,
    /// `plugins.yaml` and `plugins/`.
    pub plugins: Arc<PluginSet>,
    /// `jumps.yaml`.
    pub jumps: BTreeMap<String, Jump>,
    /// Problems in any of these files.
    pub problems: Vec<Problem>,
    /// Messages worth their own status line (skipped plugins and hot keys).
    pub announcements: Vec<String>,
}

/// Read the companion files of `config_dir`, with those of `context`
/// (`cluster`, `context` name) laid over them. Plugins and hot keys are checked
/// against the built-in bindings of `keys`.
pub fn load(config_dir: Option<&Path>, context: Option<(&str, &str)>, keys: &Keys) -> UserSettings {
    let mut problems = Vec::new();
    let mut files = config_dir.map_or_else(UserFiles::default, |d| {
        let loaded = UserFiles::load(d);
        problems.extend(loaded.warnings.iter().map(Problem::from_warning));
        loaded.value
    });
    if let (Some(dir), Some((cluster, context))) = (config_dir, context) {
        let mut warnings = Vec::new();
        files.merge_context(&paths::context_dir(dir, cluster, context), &mut warnings);
        problems.extend(warnings.iter().map(Problem::from_warning));
        if let Err(e) = load_context_config(dir, cluster, context) {
            problems.push(Problem::new(format!("{context} config.yaml"), e.summary()));
        }
    }

    let mut announcements = Vec::new();
    let taken = keys.builtin_keys();
    let builtin: Vec<&str> = taken.iter().map(String::as_str).collect();
    let (plugins, plugin_warnings) = PluginSet::from_config(&files.plugins, &builtin);
    let mut conflicts = Vec::new();
    for w in plugin_warnings {
        tracing::warn!("plugin: {w:?}");
        let mut problem = Problem::new("plugins.yaml", w.to_string());
        // Key conflicts get their own message.
        problem.announced = matches!(w, PluginWarning::BuiltinConflict { .. });
        problems.push(problem);
        if let PluginWarning::BuiltinConflict { plugin, key } = w {
            conflicts.push(format!("{plugin} ({key})"));
        }
    }
    if !conflicts.is_empty() {
        announcements.push(format!(
            "plugin skipped, its key is built in: {} (add `override: true` to use it; see :warnings)",
            conflicts.join(", ")
        ));
    }
    for w in shadowed_plugins(&files.plugins, keys) {
        tracing::warn!("plugin: {w}");
        problems.push(Problem::new("plugins.yaml", w));
    }
    // Hot keys work in every view, so no view's key is free for them.
    let mut taken = keys.all_view_keys();
    taken.extend(files.plugins.plugins.values().map(|p| p.short_cut.clone()));
    let (hotkeys, hotkey_problems) = Hotkeys::new(&files.hotkeys, &taken);
    for p in &hotkey_problems {
        tracing::warn!("hotkey: {p}");
        let mut problem = Problem::new("hotkeys.yaml", p.clone());
        problem.announced = true;
        problems.push(problem);
    }
    if !hotkey_problems.is_empty() {
        announcements.push(format!("hotkeys not bound: {}", hotkey_problems.join(", ")));
    }

    let mut registry = Registry::builtin();
    let mut columns = Vec::new();
    let mut sorts = BTreeMap::new();
    for (key, view) in &files.views.views {
        match view_key(key) {
            Ok(gvr) => {
                if !view.columns.is_empty() {
                    columns.push(UserColumns {
                        gvr: gvr.clone(),
                        columns: view.columns.clone(),
                    });
                }
                match sort_column(view) {
                    Ok(Some(sort)) => {
                        sorts.insert(gvr, sort);
                    }
                    Ok(None) => {}
                    Err(e) => problems.push(Problem::new("views.yaml", format!("{key}: {e}"))),
                }
            }
            Err(e) => problems.push(Problem::new("views.yaml", format!("{key}: {e}"))),
        }
    }
    for w in registry.merge_user_views(&columns) {
        tracing::warn!("{w}");
        problems.push(Problem::new("views.yaml", w));
    }
    // A sort column the view does not have would be ignored without a word.
    for (gvr, sort) in &sorts {
        if let Some(d) = registry.get(gvr)
            && !d.columns.iter().any(|c| c.name == sort.column)
        {
            problems.push(Problem::new(
                "views.yaml",
                format!("{gvr}: sortColumn: no column {:?}", sort.column),
            ));
        }
    }

    for p in crate::jumps::check(&files.jumps.jumps) {
        tracing::warn!("jump: {p}");
        problems.push(Problem::new("jumps.yaml", p));
    }

    UserSettings {
        aliases: files.aliases.aliases.into_iter().collect(),
        registry,
        sorts,
        hotkeys: Arc::new(hotkeys),
        plugins: Arc::new(plugins),
        jumps: files.jumps.jumps,
        problems,
        announcements,
    }
}

/// Plugins on a key that is built in on some kinds only (Flux and Argo CD,
/// ADR-0012): they keep their key on every other kind, and are shadowed on
/// these unless they have `override: true`. Scopes by short name are shadowed
/// too, without a word here: which kind a short name stands for is known only
/// once connected.
fn shadowed_plugins(plugins: &Plugins, keys: &Keys) -> Vec<String> {
    let singular = |plural: &str| match plural.strip_suffix("ies") {
        Some(stem) => format!("{stem}y"),
        None => plural.trim_end_matches('s').to_owned(),
    };
    let mut out = Vec::new();
    for (key, kinds) in keys.kind_keys() {
        for (name, p) in &plugins.plugins {
            if p.override_ || crate::actions::single_key(&p.short_cut) != Some(key) {
                continue;
            }
            let shadowed: Vec<&str> = kinds
                .iter()
                .map(String::as_str)
                .filter(|kind| {
                    p.scopes
                        .iter()
                        .any(|s| s == ALL_SCOPE || s == kind || *s == singular(kind))
                })
                .collect();
            if !shadowed.is_empty() {
                out.push(format!(
                    "plugin {name:?} is shadowed on {}: {} is a built-in key there \
                     (add `override: true` to use it there, or give it another shortCut)",
                    shadowed.join(", "),
                    p.short_cut
                ));
            }
        }
    }
    out
}

fn view_key(key: &str) -> Result<Gvr, String> {
    if key.contains('@') {
        return Err("per-namespace views (`@namespace`) are not supported".to_owned());
    }
    key.parse::<Gvr>().map_err(|e| e.to_string())
}

/// `NAME:asc|desc`, as k9s reads it (anything but `asc` is descending).
fn sort_column(view: &ViewSetting) -> Result<Option<Sort>, String> {
    if view.sort_column.is_empty() {
        return Ok(None);
    }
    match view.sort_column.split_once(':') {
        Some((column, order)) if !column.is_empty() => Ok(Some(Sort {
            column: column.to_owned(),
            ascending: order == "asc",
        })),
        _ => Err(format!(
            "sortColumn {:?} is not NAME:asc or NAME:desc",
            view.sort_column
        )),
    }
}

impl Sort {
    /// The direction for a table: `true` puts the greatest value first. An age
    /// column holds creation times, where k9s's ascending ages mean latest first.
    pub fn descending(&self, registry: &Registry, gvr: &Gvr) -> bool {
        let time = registry
            .get(gvr)
            .and_then(|d| d.columns.iter().find(|c| c.name == self.column))
            .map_or(self.column == "AGE", |c| c.ty == ColumnType::Age);
        if time {
            self.ascending
        } else {
            !self.ascending
        }
    }
}

/// The `proxy.address` of `context`'s config file, as the client wants it.
/// An unreadable file means no proxy here; it is reported on connecting.
///
/// # Errors
/// The address is not an `http://` or `socks5://` URL.
pub fn proxy_url(
    config_dir: &Path,
    cluster: &str,
    context: &str,
) -> Result<Option<http::Uri>, String> {
    let address = load_context_config(config_dir, cluster, context)
        .ok()
        .flatten()
        .and_then(|c| c.proxy)
        .map(|p| p.address.trim().to_owned())
        .filter(|a| !a.is_empty());
    address.map(|a| parse_proxy(&a)).transpose()
}

/// Connection settings of `context` (`None`: the current one): `base` with the
/// context's `proxy.address` and the TLS workarounds its config file switches
/// on (`k9rs.tls`, ADR-0016), added to those of the command line. No terminal
/// for credential plugins.
///
/// # Errors
/// The proxy address is not usable: connecting without it could reach the
/// cluster a way the user ruled out.
pub fn connect_options(
    kubeconfigs: &Kubeconfigs,
    config_dir: Option<&Path>,
    context: Option<&str>,
    base: &ConnectOptions,
) -> Result<ConnectOptions, String> {
    let name = context.or_else(|| kubeconfigs.current_context());
    let found = config_dir.zip(name.and_then(|n| kubeconfigs.context(n).map(|c| (n, c.cluster))));
    let proxy_url = found
        .as_ref()
        .map(|(dir, (name, cluster))| proxy_url(dir, cluster, name))
        .transpose()?
        .flatten();
    let tls = found.map_or(base.tls, |(dir, (name, cluster))| {
        base.tls.union(tls_options(dir, &cluster, name))
    });
    Ok(ConnectOptions {
        proxy_url,
        tls,
        ..base.clone()
    })
}

/// The TLS workarounds `context`'s config file switches on (`k9rs.tls`,
/// ADR-0016). An unreadable file switches none on; it is reported on
/// connecting.
pub fn tls_options(config_dir: &Path, cluster: &str, context: &str) -> k9rs_kube::TlsOptions {
    let tls = load_context_file(config_dir, cluster, context)
        .ok()
        .flatten()
        .map(|f| f.k9rs.tls)
        .unwrap_or_default();
    k9rs_kube::TlsOptions {
        allow_v1_client_cert: tls.allow_v1_client_cert,
        no_tls_resumption: tls.no_tls_resumption,
        trust_exact_server_cert: tls.trust_exact_server_cert,
    }
}

fn parse_proxy(address: &str) -> Result<http::Uri, String> {
    address
        .parse::<http::Uri>()
        .ok()
        .filter(|u| matches!(u.scheme_str(), Some("http" | "socks5")) && u.host().is_some())
        .ok_or_else(|| {
            // The address may hold a password: do not repeat it.
            "proxy.address of this context is not an http:// or socks5:// URL".to_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_comes_from_the_context_config() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("clusters/c/x");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(proxy_url(d.path(), "c", "x"), Ok(None));
        let write = |a: &str| {
            std::fs::write(
                dir.join("config.yaml"),
                format!("k9s:\n  proxy:\n    address: {a}\n"),
            )
            .unwrap();
        };
        write("http://10.0.0.1:3128");
        let got = proxy_url(d.path(), "c", "x").unwrap().unwrap();
        assert_eq!(got.port_u16(), Some(3128));
        write("user:hunter2@nowhere");
        let err = proxy_url(d.path(), "c", "x").unwrap_err();
        assert!(!err.contains("hunter2"), "{err}");
    }

    #[test]
    fn tls_workarounds_come_from_the_context_config_and_are_off_otherwise() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("clusters/c/x");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(tls_options(d.path(), "c", "x").is_default(), "no file");
        let file = dir.join("config.yaml");
        std::fs::write(&file, "k9rs:\n  tls:\n    trust_exact_server_cert: true\n").unwrap();
        let on = tls_options(d.path(), "c", "x");
        assert!(on.trust_exact_server_cert);
        assert!(!on.allow_v1_client_cert && !on.no_tls_resumption);
        assert!(
            tls_options(d.path(), "c", "other").is_default(),
            "another context"
        );
        std::fs::write(&file, "k9rs: [\n").unwrap();
        assert!(tls_options(d.path(), "c", "x").is_default(), "unreadable");
    }

    #[test]
    fn sort_column_follows_k9s() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("views.yaml"),
            "views:\n  v1/pods:\n    sortColumn: AGE:asc\n  apps/v1/deployments:\n    \
             sortColumn: NAME:desc\n  v1/services:\n    sortColumn: NAME\n  v1/nodes:\n    \
             sortColumn: NOPE:asc\n",
        )
        .unwrap();
        let s = load(Some(d.path()), None, &Keys::default());
        let pods = Gvr::pods();
        // Youngest first: the latest creation time on top.
        assert!(s.sorts[&pods].descending(&s.registry, &pods));
        let deploy: Gvr = "apps/v1/deployments".parse().unwrap();
        assert!(s.sorts[&deploy].descending(&s.registry, &deploy));
        // Sorting alone keeps the built-in columns.
        assert!(s.registry.get(&pods).unwrap().columns.len() > 3);
        let messages: Vec<_> = s.problems.iter().map(|p| p.message.as_str()).collect();
        assert_eq!(messages.len(), 2, "{messages:?}");
    }

    #[test]
    fn context_files_are_laid_over_the_global_ones() {
        let d = tempfile::tempdir().unwrap();
        let ctx = d.path().join("clusters/c/x");
        std::fs::create_dir_all(&ctx).unwrap();
        let write = |p: std::path::PathBuf, t: &str| std::fs::write(p, t).unwrap();
        write(
            d.path().join("aliases.yaml"),
            "aliases:\n  a: v1/pods\n  b: v1/pods\n",
        );
        write(ctx.join("aliases.yaml"), "aliases:\n  b: v1/services\n");
        write(
            ctx.join("hotkeys.yaml"),
            "hotKeys:\n  svc: {shortCut: Shift-1, command: services}\n",
        );
        write(
            ctx.join("plugins.yaml"),
            "plugins:\n  p: {shortCut: Ctrl-L, command: echo, scopes: [pods]}\n",
        );
        let s = load(Some(d.path()), Some(("c", "x")), &Keys::default());
        assert_eq!(s.aliases["a"], "v1/pods");
        assert_eq!(s.aliases["b"], "v1/services");
        assert_eq!(s.hotkeys.iter().count(), 1);
        assert!(s.plugins.get("p").is_some(), "{:?}", s.problems);
        let other = load(Some(d.path()), Some(("c", "y")), &Keys::default());
        assert_eq!(other.aliases["b"], "v1/pods");
        assert!(other.plugins.get("p").is_none());
    }

    /// The k9s Flux and Argo CD plugins lose Shift-R and Shift-Z on the kinds
    /// where those keys are built in (ADR-0012), and `:warnings` says so;
    /// other plugins on those keys keep them.
    #[test]
    fn gitops_keys_shadow_plugins_on_their_kinds_only() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../k9rs-config/tests/fixtures/k9s/plugins");
        let mut all = Plugins::default();
        for file in [
            "flux.yaml",
            "argocd.yaml",
            "cert-manager.yaml",
            "external-secrets.yaml",
            "cloudnative-pg.yaml",
            "carvel.yaml",
        ] {
            let text = std::fs::read_to_string(fixtures.join(file)).unwrap();
            let p = k9rs_config::parse_str::<Plugins>(file, &text)
                .unwrap()
                .value;
            all.plugins.extend(p.plugins);
        }
        let warned = shadowed_plugins(&all, &Keys::default());
        let names: Vec<&str> = warned.iter().filter_map(|w| w.split('"').nth(1)).collect();
        // Shift-R is force reconcile on these kinds and hard refresh on
        // Applications; Kustomizations and the sources keep the plugins'
        // Shift-R (`r` reconciles there).
        assert_eq!(
            names,
            [
                "argocd-refresh",
                "reconcile-fluxinstance",
                "reconcile-hr",
                "argocd-sync"
            ],
            "{warned:#?}"
        );
        assert!(
            warned
                .iter()
                .any(|w| w.contains("\"argocd-sync\" is shadowed on applications: Shift-Z")),
            "{warned:#?}"
        );
        // Shift-Z on Helm and OCI repositories, and Shift-R and Shift-Z of
        // cert-manager, external-secrets, CloudNativePG and Carvel, are left
        // alone: no plugin is skipped for them either.
        let builtin = Keys::default().builtin_keys();
        let builtin: Vec<&str> = builtin.iter().map(String::as_str).collect();
        let (set, warnings) = PluginSet::from_config(&all, &builtin);
        let skipped = |w: &PluginWarning| {
            matches!(w, PluginWarning::BuiltinConflict { key, .. }
                if key == "Shift-R" || key == "Shift-Z")
        };
        assert!(!warnings.iter().any(skipped), "{warnings:?}");
        for name in ["reconcile-helm-repo", "cert-renew", "argocd-sync"] {
            assert!(set.get(name).is_some(), "{name}");
        }
    }

    /// The why and timeline keys shadow plugins of the k9s community
    /// collection (argocd on Shift-Y, flux and carvel on Shift-T): `:warnings`
    /// lists them.
    #[test]
    fn plugins_on_the_why_and_timeline_keys_are_reported() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("plugins.yaml"),
            "plugins:\n  \
             argocd: {shortCut: Shift-Y, command: argocd, scopes: [applications]}\n  \
             trace: {shortCut: Shift-T, command: flux, scopes: [kustomizations]}\n  \
             moved: {shortCut: Shift-T, override: true, command: kctrl, scopes: [apps]}\n",
        )
        .unwrap();
        let s = load(Some(d.path()), None, &Keys::default());
        let reported: Vec<&str> = s
            .problems
            .iter()
            .filter(|p| p.file == "plugins.yaml")
            .map(|p| p.message.as_str())
            .collect();
        assert_eq!(reported.len(), 2, "{reported:?}");
        assert!(
            reported.iter().any(|m| m.contains("\"argocd\"")),
            "{reported:?}"
        );
        assert!(
            reported.iter().any(|m| m.contains("\"trace\"")),
            "{reported:?}"
        );
        // `override: true` takes the key back, silently.
        assert!(
            !reported.iter().any(|m| m.contains("\"moved\"")),
            "{reported:?}"
        );
    }
}
