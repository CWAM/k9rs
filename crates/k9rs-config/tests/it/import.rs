#![expect(
    clippy::similar_names,
    reason = "test code: paired k9s and k9rs names read alike"
)]
//! Import tests on simulated Linux/macOS/legacy layouts in temp dirs.

use std::fs;
use std::path::{Path, PathBuf};

use k9rs_config::import::{
    Action, ChangeKind, ImportLock, ItemKind, KubeconfigVia, apply_import, diff_since_lock,
    discover, plan_import,
};
use k9rs_config::paths::config_dir_in;
use k9rs_config::{Env, K9rsConfig, Os};
use tempfile::TempDir;

const KUBECONFIG: &str = "apiVersion: v1\nkind: Config\ncurrent-context: a\nusers:\n- name: u\n  user:\n    token: SECRET-TOKEN\n";

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

/// Populate a k9s config dir.
fn k9s_dir(dir: &Path, cfg_name: &str) {
    write(
        &dir.join(cfg_name),
        "k9s:\n  refreshRate: 5\n  readOnly: true\n  ui:\n    skin: nord\n    bogusKey: 1\n",
    );
    write(
        &dir.join("aliases.yaml"),
        "aliases:\n  dp: apps/v1/deployments\n",
    );
    write(
        &dir.join("hotkeys.yaml"),
        "hotKeys:\n  f1:\n    shortCut: F1\n    command: pods\n",
    );
    write(
        &dir.join("views.yaml"),
        "views:\n  v1/pods:\n    columns: [NAME, AGE]\n",
    );
    write(
        &dir.join("plugins.yaml"),
        "plugins:\n  x:\n    shortCut: Shift-X\n    description: d\n    scopes: [po]\n    command: echo\n",
    );
    write(
        &dir.join("jumps.yaml"),
        "jumps:\n  v1/pods:\n    targetGVR: v1/services\n",
    );
    write(
        &dir.join("skins/nord.yaml"),
        "k9s:\n  body:\n    fgColor: white\n",
    );
    write(
        &dir.join("skins/broken.yaml"),
        "k9s:\n  info:\n    - fgColor: fred\n",
    );
    write(
        &dir.join("plugins/snip.yaml"),
        "shortCut: Shift-S\ndescription: s\nscopes: [po]\ncommand: ls\n",
    );
}

fn ctx(dir: &Path, cluster: &str, context: &str) {
    write(
        &dir.join("clusters")
            .join(cluster)
            .join(context)
            .join("config.yaml"),
        "k9s:\n  cluster: c1\n  namespace:\n    active: kube-system\n    favorites: [default, kube-system]\n  view:\n    active: dp\n  featureGates:\n    nodeShell: true\n",
    );
}

struct Sandbox {
    _tmp: TempDir,
    home: PathBuf,
    env: Env,
}

fn sandbox(os: Os) -> Sandbox {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let env = Env::new(os, &home);
    Sandbox {
        _tmp: tmp,
        home,
        env,
    }
}

/// The default ticks plus every kubeconfig, which are not ticked by default.
fn with_kubeconfigs(plan: &k9rs_config::import::ImportPlan) -> std::collections::BTreeSet<usize> {
    let mut sel = plan.default_selection();
    sel.extend((0..plan.items.len()).filter(|i| plan.items[*i].kind == ItemKind::Kubeconfig));
    sel
}

fn run_import(
    env: &Env,
) -> (
    k9rs_config::import::ImportPlan,
    k9rs_config::import::ImportReport,
) {
    let d = discover(env);
    let plan = plan_import(&d);
    let rep = apply_import(&plan, &with_kubeconfigs(&plan));
    (plan, rep)
}

#[test]
fn linux_xdg_layout_full_import() {
    let sb = sandbox(Os::Linux);
    k9s_dir(&sb.home.join(".config/k9s"), "config.yaml");
    ctx(&sb.home.join(".local/share/k9s"), "cl", "ct");
    // k9s keeps more than `config.yaml` per context.
    write(
        &sb.home.join(".local/share/k9s/clusters/cl/ct/aliases.yaml"),
        "aliases:\n  a: v1/pods\n",
    );
    write(&sb.home.join(".kube/config"), KUBECONFIG);

    let d = discover(&sb.env);
    assert_eq!(
        d.k9s_dir.as_ref().unwrap().path,
        sb.home.join(".config/k9s")
    );
    assert!(!d.k9s_dir.as_ref().unwrap().legacy);
    assert_eq!(d.contexts.len(), 1);
    assert_eq!(d.kubeconfigs.len(), 1);

    let (plan, rep) = run_import(&sb.env);
    assert!(rep.failed.is_empty(), "{:?}", rep.failed);
    // broken skin was skipped in the plan, not applied
    let broken = plan
        .items
        .iter()
        .position(|i| i.kind == ItemKind::Skin("broken.yaml".into()))
        .unwrap();
    assert!(matches!(plan.items[broken].action, Action::Skip(_)));
    assert!(!rep.applied.iter().any(|a| a.index == broken));
    // unknown key shows up as an item warning on settings
    let settings = plan
        .items
        .iter()
        .find(|i| i.kind == ItemKind::Settings)
        .unwrap();
    assert!(
        settings.warnings.iter().any(|w| w.contains("bogusKey")),
        "{:?}",
        settings.warnings
    );

    let dest = sb.home.join(".config/k9rs");
    for f in [
        "config.yaml",
        "aliases.yaml",
        "hotkeys.yaml",
        "views.yaml",
        "plugins.yaml",
        "jumps.yaml",
        "skins/nord.yaml",
        "plugins/snip.yaml",
        "clusters/cl/ct/aliases.yaml",
        "import.lock",
    ] {
        assert!(dest.join(f).is_file(), "missing {f}");
    }
    assert!(!dest.join("skins/broken.yaml").exists());

    // config.yaml carries the settings + the kubeconfig *path*, never its content.
    let cfg_text = fs::read_to_string(dest.join("config.yaml")).unwrap();
    assert!(!cfg_text.contains("SECRET-TOKEN"));
    let cfg = K9rsConfig::load_dir(Some(&dest));
    assert!(!cfg.first_run);
    assert!(cfg.warnings.is_empty(), "{:?}", cfg.warnings);
    assert!(cfg.config.read_only);
    assert!((cfg.config.refresh_rate - 5.0).abs() < f32::EPSILON);
    assert_eq!(cfg.config.ui.skin, "nord");
    assert_eq!(cfg.config.k9rs.kubeconfigs, ["~/.kube/config"]);

    // per-context: favourites kept in config, active ns/view moved to state.
    let ctx_cfg = fs::read_to_string(dest.join("clusters/cl/ct/config.yaml")).unwrap();
    assert!(ctx_cfg.contains("favorites"));
    let parsed: k9rs_config::k9s::ContextConfigFile = serde_saphyr::from_str(&ctx_cfg).unwrap();
    assert!(parsed.k9s.namespace.active.is_empty() && parsed.k9s.view.active.is_empty());
    assert_eq!(parsed.k9s.namespace.favorites, ["default", "kube-system"]);
    assert!(parsed.k9s.feature_gates.node_shell);
    let state = fs::read_to_string(sb.home.join(".local/state/k9rs/state.yaml")).unwrap();
    assert!(
        state.contains("cl/ct") && state.contains("kube-system") && state.contains("dp"),
        "{state}"
    );

    // lock: hashes for files, none for kubeconfigs
    let lock = ImportLock::load(&dest).unwrap().unwrap();
    assert_eq!(lock.version, 1);
    assert!(lock.entries.iter().any(
        |e| e.kind == "aliases" && e.hash.as_deref().is_some_and(|h| h.starts_with("sha256:"))
    ));
    assert!(
        lock.entries
            .iter()
            .any(|e| e.kind == "kubeconfig" && e.hash.is_none())
    );
    assert_eq!(lock.k9s_layout.as_deref(), Some("xdg"));

    // k9s files untouched
    assert!(
        fs::read_to_string(sb.home.join(".config/k9s/config.yaml"))
            .unwrap()
            .contains("bogusKey")
    );
}

#[test]
fn macos_layout() {
    let sb = sandbox(Os::MacOs);
    let lib = sb.home.join("Library/Application Support");
    k9s_dir(&lib.join("k9s"), "config.yaml");
    ctx(&lib.join("k9s"), "cl", "ct"); // data dir == config dir on macOS: dedup
    let d = discover(&sb.env);
    assert_eq!(d.k9s_dir.as_ref().unwrap().path, lib.join("k9s"));
    assert_eq!(d.contexts.len(), 1);
    assert_eq!(
        d.dest_config_dir.as_deref(),
        Some(lib.join("k9rs").as_path())
    );
    let (_, rep) = run_import(&sb.env);
    assert!(rep.failed.is_empty(), "{:?}", rep.failed);
    assert!(lib.join("k9rs/config.yaml").is_file());
}

#[test]
fn xdg_config_home_and_k9s_config_dir_override() {
    let sb = sandbox(Os::Linux);
    let xdg = sb.home.join("xdg");
    k9s_dir(&xdg.join("k9s"), "config.yaml");
    let custom = sb.home.join("custom");
    k9s_dir(&custom, "config.yaml");
    let env = sb
        .env
        .clone()
        .with_var("XDG_CONFIG_HOME", xdg.display().to_string());
    assert_eq!(discover(&env).k9s_dir.unwrap().path, xdg.join("k9s"));
    let env = env.with_var("K9S_CONFIG_DIR", custom.display().to_string());
    let d = discover(&env);
    assert_eq!(d.k9s_dir.unwrap().path, custom);
    assert_eq!(d.other_k9s_dirs.len(), 1);
    assert!(
        d.warnings
            .iter()
            .any(|w| w.message.contains("another k9s config dir"))
    );
}

#[test]
fn legacy_dot_k9s_with_config_yml() {
    let sb = sandbox(Os::Linux);
    k9s_dir(&sb.home.join(".k9s"), "config.yml");
    ctx(&sb.home.join(".k9s"), "cl", "ct");
    let d = discover(&sb.env);
    let k = d.k9s_dir.as_ref().unwrap();
    assert!(k.legacy);
    assert_eq!(
        k.config_file.as_deref(),
        Some(sb.home.join(".k9s/config.yml").as_path())
    );
    assert_eq!(d.contexts.len(), 1);
    let (_, rep) = run_import(&sb.env);
    assert!(rep.failed.is_empty(), "{:?}", rep.failed);
    let lock = ImportLock::load(&sb.home.join(".config/k9rs"))
        .unwrap()
        .unwrap();
    assert_eq!(lock.k9s_layout.as_deref(), Some("legacy"));
}

#[test]
fn kubeconfig_env_list_and_kube_dir_filtering() {
    // The host's own OS: `$KUBECONFIG` holds real paths, split as there.
    let sb = sandbox(Os::current());
    let a = sb.home.join("a.kubeconfig");
    let b = sb.home.join("b.kubeconfig");
    write(&a, KUBECONFIG);
    write(&b, KUBECONFIG);
    write(&sb.home.join(".kube/config"), KUBECONFIG);
    write(&sb.home.join(".kube/prod.yaml"), KUBECONFIG);
    write(&sb.home.join(".kube/staging.yml"), KUBECONFIG);
    write(&sb.home.join(".kube/config-eks"), KUBECONFIG);
    // not kubeconfigs
    write(
        &sb.home.join(".kube/values.yaml"),
        "replicas: 3\nimage: nginx\n",
    );
    write(
        &sb.home.join(".kube/other.yaml"),
        "kind: Deployment\napiVersion: apps/v1\n",
    );
    write(
        &sb.home.join(".kube/config.bak.yaml"),
        "this: [is: not\n  valid yaml",
    );
    write(&sb.home.join(".kube/notes.txt"), KUBECONFIG);
    write(&sb.home.join(".kube/cache/discovery.yaml"), KUBECONFIG);
    let plain = sb.home.join("plain.yaml");
    write(&plain, "foo: bar\n");

    let kc = std::env::join_paths([&a, &b, &plain, &sb.home.join("missing")]).unwrap();
    let env = sb.env.clone().with_var("KUBECONFIG", kc.to_string_lossy());
    let d = discover(&env);
    let paths: Vec<_> = d
        .kubeconfigs
        .iter()
        .map(|k| k.path.strip_prefix(&sb.home).unwrap().to_path_buf())
        .collect();
    let want: Vec<_> = [
        "a.kubeconfig",
        "b.kubeconfig",
        ".kube/config",
        ".kube/config-eks",
        ".kube/prod.yaml",
        ".kube/staging.yml",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    assert_eq!(paths, want);
    assert_eq!(d.kubeconfigs[0].via, KubeconfigVia::EnvVar);
    assert_eq!(d.kubeconfigs[2].via, KubeconfigVia::Default);
    // listed in KUBECONFIG but not a kubeconfig → warning
    assert!(d.warnings.iter().any(|w| w.file.ends_with("plain.yaml")));

    // import records paths only
    let plan = plan_import(&d);
    assert!(
        plan.items
            .iter()
            .all(|i| i.kind == ItemKind::Kubeconfig && i.action == Action::Reference)
    );
    let rep = apply_import(&plan, &with_kubeconfigs(&plan));
    assert!(rep.failed.is_empty(), "{:?}", rep.failed);
    let cfg = K9rsConfig::load_dir(Some(&config_dir_in(&sb.env).unwrap())).config;
    assert_eq!(cfg.k9rs.kubeconfigs.len(), 6);
    assert!(
        cfg.k9rs
            .kubeconfigs
            .contains(&"~/.kube/prod.yaml".to_owned())
    );
    // The merge order: the default file first (its `current-context` wins, as
    // for kubectl), the `$KUBECONFIG` files of that day last.
    assert_eq!(cfg.k9rs.kubeconfigs[0], "~/.kube/config");
    assert_eq!(cfg.k9rs.kubeconfigs[5], "~/b.kubeconfig");
    assert!(plan.default_selection().is_empty());
    let all = fs::read_to_string(config_dir_in(&sb.env).unwrap().join("config.yaml")).unwrap();
    assert!(!all.contains("SECRET-TOKEN"));
    assert!(!config_dir_in(&sb.env).unwrap().join(".kube").exists());

    // re-import is idempotent (no duplicates)
    let rep = apply_import(&plan, &with_kubeconfigs(&plan));
    assert!(rep.failed.is_empty(), "{:?}", rep.failed);
    let cfg = K9rsConfig::load_dir(Some(&config_dir_in(&sb.env).unwrap())).config;
    assert_eq!(cfg.k9rs.kubeconfigs.len(), 6);
}

#[test]
fn nothing_found_is_empty_discovery() {
    let sb = sandbox(Os::Linux);
    write(&sb.home.join(".kube/values.yaml"), "replicas: 3\n");
    let d = discover(&sb.env);
    assert!(d.is_empty());
    let plan = plan_import(&d);
    assert!(plan.items.is_empty(), "{:?}", plan.items);
    let rep = apply_import(&plan, &plan.default_selection());
    assert!(rep.applied.is_empty() && rep.lock_path.is_none());
    assert!(!sb.home.join(".config/k9rs").exists());
}

#[test]
fn selection_is_respected_and_existing_k9rs_section_kept() {
    let sb = sandbox(Os::Linux);
    k9s_dir(&sb.home.join(".config/k9s"), "config.yaml");
    let dest = sb.home.join(".config/k9rs");
    write(
        &dest.join("config.yaml"),
        "k9rs:\n  fps: 90\n  keymap: vim\n",
    );
    let d = discover(&sb.env);
    let plan = plan_import(&d);
    let settings = plan
        .items
        .iter()
        .position(|i| i.kind == ItemKind::Settings)
        .unwrap();
    assert_eq!(plan.items[settings].action, Action::Overwrite);
    let sel = std::iter::once(settings).collect();
    let rep = apply_import(&plan, &sel);
    assert_eq!(rep.applied.len(), 1);
    assert!(!dest.join("aliases.yaml").exists());
    let c = K9rsConfig::load_dir(Some(&dest)).config;
    assert_eq!(c.k9rs.fps, 90);
    assert_eq!(c.k9rs.keymap, "vim");
    assert!(c.read_only);
}

#[test]
fn invalid_existing_k9rs_config_is_not_clobbered() {
    let sb = sandbox(Os::Linux);
    k9s_dir(&sb.home.join(".config/k9s"), "config.yaml");
    let dest = sb.home.join(".config/k9rs");
    write(&dest.join("config.yaml"), "k9rs: [oops\n");
    let (_, rep) = run_import(&sb.env);
    assert!(!rep.failed.is_empty(), "nothing failed");
    assert_eq!(
        fs::read_to_string(dest.join("config.yaml")).unwrap(),
        "k9rs: [oops\n"
    );
    // other files still imported
    assert!(dest.join("aliases.yaml").is_file());
    // and loading the broken file warns instead of panicking
    let out = K9rsConfig::load_dir(Some(&dest));
    assert!(out.warnings.iter().any(|w| w.message.contains("skipped")));
    assert_eq!(out.config, K9rsConfig::default());
}

#[test]
fn diff_since_lock_reports_changes() {
    let sb = sandbox(Os::Linux);
    let k = sb.home.join(".config/k9s");
    k9s_dir(&k, "config.yaml");
    write(&sb.home.join(".kube/config"), KUBECONFIG);
    run_import(&sb.env);
    let dest = sb.home.join(".config/k9rs");
    let lock = ImportLock::load(&dest).unwrap().unwrap();
    let changed = diff_since_lock(&lock, &discover(&sb.env));
    assert!(changed.is_empty(), "{changed:?}");

    write(
        &k.join("aliases.yaml"),
        "aliases:\n  dp: apps/v1/deployments\n  x: v1/pods\n",
    );
    fs::remove_file(k.join("jumps.yaml")).unwrap();
    write(
        &k.join("skins/new.yaml"),
        "k9s:\n  body:\n    fgColor: red\n",
    );
    write(&sb.home.join(".kube/more.yaml"), KUBECONFIG);
    let diff = diff_since_lock(&lock, &discover(&sb.env));
    let has = |kind: &str, ch: ChangeKind| diff.iter().any(|c| c.kind == kind && c.change == ch);
    assert!(has("aliases", ChangeKind::Changed), "{diff:?}");
    assert!(has("jumps", ChangeKind::Removed), "{diff:?}");
    assert!(has("skin", ChangeKind::Added), "{diff:?}");
    assert!(has("kubeconfig", ChangeKind::Added), "{diff:?}");
    assert_eq!(diff.len(), 4, "{diff:?}");
}

#[test]
fn writes_stay_inside_k9rs_dirs() {
    // A hostile skin name cannot escape the skins dir.
    let sb = sandbox(Os::Linux);
    let k = sb.home.join(".config/k9s");
    k9s_dir(&k, "config.yaml");
    let d = discover(&sb.env);
    let mut plan = plan_import(&d);
    let idx = plan
        .items
        .iter()
        .position(|i| matches!(i.kind, ItemKind::Skin(_)) && i.importable())
        .unwrap();
    plan.items[idx].dest = sb.home.join("evil.yaml");
    let rep = apply_import(&plan, &std::iter::once(idx).collect());
    assert_eq!(rep.failed.len(), 1);
    assert!(!sb.home.join("evil.yaml").exists());
}

#[test]
fn env_and_cli_layering() {
    let sb = sandbox(Os::Linux);
    let dest = sb.home.join(".config/k9rs");
    write(
        &dest.join("config.yaml"),
        "k9s:\n  refreshRate: 4\nk9rs:\n  fps: 20\n  keymap: vim\n",
    );
    let env = sb
        .env
        .clone()
        .with_var("K9RS_FPS", "45")
        .with_var("K9RS_READ_ONLY", "true")
        .with_var("K9RS_REFRESH_RATE", "zzz");
    let out = K9rsConfig::load(&env);
    assert!(!out.first_run);
    assert_eq!(out.config.k9rs.fps, 45); // env beats file
    assert_eq!(out.config.k9rs.keymap, "vim"); // file beats default
    assert!(out.config.read_only);
    assert!((out.config.refresh_rate - 4.0).abs() < f32::EPSILON); // bad env ignored
    assert!(out.warnings.iter().any(|w| w.file == "K9RS_REFRESH_RATE"));
    let mut c = out.config;
    c.apply_cli(&k9rs_config::CliOverrides {
        fps: Some(10),
        read_only: Some(false),
        ..Default::default()
    });
    assert_eq!(c.k9rs.fps, 10);
    assert!(!c.read_only);
    assert!(K9rsConfig::load(&sandbox(Os::Linux).env).first_run);
}

#[test]
fn update_leaves_unchanged_sources_alone_and_backs_up_what_it_replaces() {
    let sb = sandbox(Os::Linux);
    let k9s = sb.home.join(".config/k9s");
    write(
        &k9s.join("aliases.yaml"),
        "aliases:\n  dd: apps/v1/deployments\n",
    );
    write(&k9s.join("hotkeys.yaml"), "hotKeys: {}\n");
    let (_, rep) = run_import(&sb.env);
    assert!(rep.backups.is_empty(), "{:?}", rep.backups);
    let dest = sb.home.join(".config/k9rs");
    // Edited in k9rs since; only the hotkeys change in k9s.
    write(&dest.join("aliases.yaml"), "aliases:\n  mine: v1/pods\n");
    write(&dest.join("hotkeys.yaml"), "hotKeys: {}\n# mine\n");
    write(&k9s.join("hotkeys.yaml"), "hotKeys: {}\n# theirs\n");

    let plan = plan_import(&discover(&sb.env));
    let lock = ImportLock::load(&dest).unwrap();
    let sel = k9rs_config::import::update_selection(&plan, lock.as_ref());
    let rep = apply_import(&plan, &sel);
    let read = |n: &str| fs::read_to_string(dest.join(n)).unwrap();
    assert!(read("aliases.yaml").contains("mine"), "source unchanged");
    assert!(read("hotkeys.yaml").contains("theirs"));
    assert_eq!(rep.backups, [dest.join("hotkeys.yaml.bak")]);
    assert!(read("hotkeys.yaml.bak").contains("mine"));

    // A second replacement does not lose the first copy.
    write(&k9s.join("hotkeys.yaml"), "hotKeys: {}\n# again\n");
    let plan = plan_import(&discover(&sb.env));
    let rep = apply_import(&plan, &plan.default_selection());
    assert!(
        rep.backups.contains(&dest.join("hotkeys.yaml.bak.1")),
        "{:?}",
        rep.backups
    );
    assert!(read("hotkeys.yaml.bak").contains("mine"));
}

#[test]
fn a_skipped_import_is_remembered() {
    let sb = sandbox(Os::Linux);
    let dest = sb.home.join(".config/k9rs");
    k9rs_config::import::mark_skipped(&dest).unwrap();
    let loaded = K9rsConfig::load(&sb.env);
    assert!(!loaded.first_run);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.config, K9rsConfig::default());
    // It never replaces a config file.
    write(&dest.join("config.yaml"), "k9rs:\n  fps: 90\n");
    k9rs_config::import::mark_skipped(&dest).unwrap();
    assert_eq!(K9rsConfig::load(&sb.env).config.k9rs.fps, 90);
}
