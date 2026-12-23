//! Startup: config, first-run import, kubeconfig discovery, wiring and the main loop.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use color_eyre::eyre::{Result, WrapErr, eyre};
use k9rs_config::import::{self, ImportPlan};
use k9rs_config::migrate::migrate_legacy;
use k9rs_config::state::StateFile;
use k9rs_config::{CliOverrides, Env, K9rsConfig, UserFiles, paths};
use k9rs_core::Gvr;
use k9rs_kube::Kubeconfigs;
use k9rs_plugin::PluginWarning;
use k9rs_resources::{Registry, UserColumns};
use k9rs_tui::chrome::ChromeOptions;
use k9rs_tui::keymap::Preset;
use k9rs_tui::{App, ColorMode, terminal};
use std::io::Write as _;

use crate::actions::{Runtime, TuiSuspend};
use crate::cli::{Cli, ImportArgs};
use crate::clipboard::SystemClipboard;
use crate::command::NsArg;
use crate::config_errors::Problem;
use crate::controller::{AppController, AppState, ControllerConfig};
use crate::hotkeys::Hotkeys;
use crate::import_ui::{Decision, ImportPreview, Outcome};
use crate::keys::Keys;
use crate::msg::CtlMsg;
use crate::root::Root;
use crate::shell::ExecSettings;
use crate::terminal_title::{Retitle, TerminalTitle};
use crate::theme_setup::ThemeSource;

/// Discover and plan an import from the real environment.
pub fn plan(env: &Env) -> ImportPlan {
    import::plan_import(&import::discover(env))
}

/// Move files written by earlier builds to their current places (ADR-0011).
fn migrate(env: &Env) {
    let config = paths::config_dir_in(env);
    let state = paths::state_dir_in(env);
    for line in migrate_legacy(config.as_deref(), state.as_deref()) {
        tracing::warn!("migration: {line}");
    }
}

fn report(r: &import::ImportReport) {
    eprintln!(
        "imported {} item(s), skipped {}, failed {}",
        r.applied.len(),
        r.skipped.len(),
        r.failed.len()
    );
    for (i, why) in &r.failed {
        eprintln!("  failed #{i}: {why}");
    }
}

/// `k9rs config import`: non-interactive with `--yes`, otherwise the preview screen.
pub async fn config_import(args: &ImportArgs) -> Result<()> {
    let env = Env::from_process();
    migrate(&env);
    let plan = plan(&env);
    if plan.items.is_empty() {
        eprintln!("nothing to import");
        return Ok(());
    }
    if args.update {
        return update_import(&env, &plan, args.yes);
    }
    if args.yes {
        report(&import::apply_import(&plan, &plan.default_selection()));
        return Ok(());
    }
    interactive_import(&plan).await
}

/// `config import --update`: show what changed since the last import, then
/// apply the changed and new items once confirmed.
fn update_import(env: &Env, plan: &ImportPlan, yes: bool) -> Result<()> {
    let lock = import::ImportLock::load(&plan.dest_config_dir)
        .map_err(|e| eyre!("cannot read the import lock: {}", e.summary()))?;
    match &lock {
        Some(lock) => {
            let changes = import::diff_since_lock(lock, &import::discover(env));
            if changes.is_empty() {
                println!("no imported source changed or was removed");
            }
            for c in changes {
                println!("{:?}: {} {}", c.change, c.kind, c.source.display());
            }
        }
        None => println!("nothing was imported before"),
    }
    let selection = plan.default_selection();
    if selection.is_empty() {
        println!("nothing to apply");
        return Ok(());
    }
    println!("would write:");
    for item in selection.iter().filter_map(|i| plan.items.get(*i)) {
        println!(
            "  {:?} {} <- {}",
            item.action,
            item.dest.display(),
            item.source.display()
        );
    }
    if !yes {
        print!("apply? [y/N] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!("nothing changed");
            return Ok(());
        }
    }
    report(&import::apply_import(plan, &selection));
    Ok(())
}

async fn interactive_import(plan: &ImportPlan) -> Result<()> {
    let outcome: Outcome = Rc::new(RefCell::new(None));
    let mut tui = terminal::init().wrap_err("cannot initialise the terminal")?;
    let mut app = App::new(Box::new(ImportPreview::new(plan, outcome.clone())));
    let result = app.run(&mut tui).await;
    terminal::restore().wrap_err("cannot restore the terminal")?;
    result.wrap_err("import preview failed")?;
    let decision = outcome.borrow().clone();
    if let Some(Decision::Import(sel)) = decision {
        report(&import::apply_import(plan, &sel));
    }
    Ok(())
}

fn user_views(files: &UserFiles) -> Vec<UserColumns> {
    files
        .views
        .views
        .iter()
        .filter(|(k, _)| !k.contains('@'))
        .filter_map(|(k, v)| {
            Some(UserColumns {
                gvr: k.parse::<Gvr>().ok()?,
                columns: v.columns.clone(),
            })
        })
        .collect()
}

/// Run the application.
pub async fn run(cli: Cli) -> Result<()> {
    let env = Env::from_process();
    migrate(&env);
    let mut loaded = K9rsConfig::load(&env);
    if loaded.first_run && !cli.no_import {
        let p = plan(&env);
        if !p.items.is_empty() {
            interactive_import(&p).await?;
            loaded = K9rsConfig::load(&env);
        }
    }
    for w in &loaded.warnings {
        tracing::warn!("config: {w:?}");
    }
    let mut problems: Vec<Problem> = loaded.warnings.iter().map(Problem::from_warning).collect();
    let mut config = loaded.config;
    config.apply_cli(&CliOverrides {
        read_only: cli.readonly.then_some(true),
        refresh_rate: cli.refresh,
        headless: cli.headless.then_some(true),
        logoless: cli.logoless.then_some(true),
        crumbsless: cli.crumbsless.then_some(true),
        skin: cli.skin.clone(),
        keymap: cli.keymap.clone(),
        fps: cli.fps,
        default_view: cli.command.clone(),
        kubeconfigs: (!cli.kubeconfig.is_empty()).then(|| cli.kubeconfig.clone()),
        ..CliOverrides::default()
    });

    let config_dir = paths::config_dir_in(&env);
    let files = config_dir
        .as_deref()
        .map(|d| {
            let loaded = UserFiles::load(d);
            problems.extend(loaded.warnings.iter().map(Problem::from_warning));
            loaded.value
        })
        .unwrap_or_default();
    let preset = match config.k9rs.keymap.as_str() {
        "vim" => Preset::Vim,
        "emacs" => Preset::Emacs,
        "" | "default" | "k9s" => Preset::K9s,
        other => {
            problems.push(Problem::new(
                "config.yaml",
                format!("unknown k9rs.keymap {other:?} (k9s, vim or emacs); using the k9s keys"),
            ));
            Preset::K9s
        }
    };
    let (keys, key_problems) = Keys::load(preset, &files.keymap);
    for p in key_problems {
        tracing::warn!("keymap: {p}");
        problems.push(Problem::new("keymap.yaml", p));
    }
    let keys = std::sync::Arc::new(keys);
    let taken = keys.builtin_keys();
    let builtin: Vec<&str> = taken.iter().map(String::as_str).collect();
    let (plugin_set, plugin_warnings) =
        k9rs_plugin::PluginSet::from_config(&files.plugins, &builtin);
    let mut conflicts = Vec::new();
    for w in plugin_warnings {
        tracing::warn!("plugin: {w:?}");
        let mut problem = Problem::new("plugins.yaml", w.to_string());
        // Key conflicts get their own message below.
        problem.announced = matches!(w, PluginWarning::BuiltinConflict { .. });
        problems.push(problem);
        if let PluginWarning::BuiltinConflict { plugin, key } = w {
            conflicts.push(format!("{plugin} ({key})"));
        }
    }
    let mut taken = keys.all_view_keys();
    taken.extend(files.plugins.plugins.values().map(|p| p.short_cut.clone()));
    let (hotkeys, hotkey_problems) = Hotkeys::new(&files.hotkeys, &taken);
    for p in &hotkey_problems {
        tracing::warn!("hotkey: {p}");
        let mut problem = Problem::new("hotkeys.yaml", p.clone());
        // Announced by their own message below.
        problem.announced = true;
        problems.push(problem);
    }
    let hotkeys = std::sync::Arc::new(hotkeys);
    let mut registry = Registry::builtin();
    for w in registry.merge_user_views(&user_views(&files)) {
        tracing::warn!("{w}");
        problems.push(Problem::new("views.yaml", w.clone()));
    }

    let kubeconfigs = if config.k9rs.kubeconfigs.is_empty() {
        Kubeconfigs::from_env()
    } else {
        Kubeconfigs::load(&config.k9rs.kubeconfigs)
    }
    .wrap_err("cannot load kubeconfig")?;

    let namespace = if cli.all_namespaces {
        Some(NsArg::All)
    } else {
        cli.namespace.as_deref().map(NsArg::parse)
    };
    let mut ccfg = ControllerConfig::new(kubeconfigs);
    ccfg.context = cli.context.clone();
    ccfg.namespace = namespace;
    if !config.default_view.is_empty() {
        ccfg.initial_command.clone_from(&config.default_view);
    }
    ccfg.state = AppState {
        read_only: config.read_only,
    };
    ccfg.cli_read_only = cli.readonly;
    ccfg.allow_read_only_override = env
        .var("K9RS_ALLOW_READONLY_OVERRIDE")
        .is_some_and(|v| matches!(v, "1" | "true"));
    ccfg.state_path = StateFile::path_in(&env);
    ccfg.cache_dir = paths::state_dir_in(&env).map(|d| d.join("discovery"));
    ccfg.aliases = files
        .aliases
        .aliases
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect::<BTreeMap<_, _>>();
    ccfg.registry = registry;
    ccfg.views.clone_from(&config.k9rs.views);
    ccfg.default_filters
        .clone_from(&config.k9rs.default_filters);
    // k9rs watches, so there is no view to refresh: `--refresh` paces the one
    // thing that is polled.
    ccfg.metrics_interval = match cli.refresh.filter(|r| r.is_finite() && *r > 0.0) {
        Some(secs) => std::time::Duration::from_secs_f32(secs.clamp(1.0, 3600.0)),
        None => std::time::Duration::from_secs(u64::from(config.k9rs.metrics_interval_secs.max(1))),
    };
    ccfg.hotkeys = hotkeys.clone();
    ccfg.jumps.clone_from(&files.jumps.jumps);
    ccfg.sync_kubectl_context = config.k9rs.sync_kubectl_context;

    let themes = ThemeSource {
        config_dir: config_dir.clone(),
        config_skin: config.ui.skin.clone(),
        forced: cli.skin.is_some(),
        mode: ColorMode::detect(),
    };
    ccfg.exec = std::sync::Arc::new(ExecSettings {
        legacy_exec: cli.legacy_exec,
        shell_pod: config.shell_pod.clone(),
        port_forward_address: config.port_forward_address.clone(),
        restore_port_forwards: config.k9rs.restore_port_forwards,
        forwards_path: ccfg.state_path.clone(),
        ..ExecSettings::default()
    });
    let context = cli
        .context
        .clone()
        .or_else(|| ccfg.kubeconfigs.current_context().map(str::to_owned))
        .unwrap_or_default();
    let cluster = ccfg.kubeconfigs.context(&context).map(|c| c.cluster);
    let theme = themes.for_context(cluster.as_deref().unwrap_or_default(), &context);
    ccfg.themes = Some(themes);
    ccfg.config_dir.clone_from(&config_dir);
    ccfg.logger = config.logger.clone();
    ccfg.json_pretty = config.k9rs.logs.json_pretty;
    ccfg.theme = theme.theme.clone();
    if let (Some(dir), Some(cluster)) = (config_dir.as_deref(), cluster.as_deref())
        && let Err(e) = k9rs_config::load_context_config(dir, cluster, &context)
    {
        problems.push(Problem::new(format!("{context} config.yaml"), e.summary()));
    }
    if let Some(w) = &theme.warning {
        problems.push(Problem::new("skin", w.clone()));
    }
    ccfg.problems = problems;

    let mouse = config.ui.enable_mouse;
    let mut tui = terminal::init_with(mouse).wrap_err("cannot initialise the terminal")?;
    assert!(!cli.debug_panic, "--debug-panic: simulated crash");
    let (ui_tx, ui_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ctl_tx, ctl_rx) = tokio::sync::mpsc::unbounded_channel();
    let stdout = || Box::new(std::io::stdout()) as Box<dyn std::io::Write>;
    let title = TerminalTitle::new(Box::new(std::io::stdout()));
    let current_title = title.current();
    // The app's sender only exists once it owns the root.
    let wake_tx = std::sync::Arc::new(std::sync::OnceLock::<
        tokio::sync::mpsc::UnboundedSender<k9rs_core::Action>,
    >::new());
    let wake = {
        let tx = wake_tx.clone();
        std::sync::Arc::new(move || {
            if let Some(tx) = tx.get() {
                let _ = tx.send(k9rs_core::Action::Render);
            }
        })
    };
    let root = Root::new(ctl_tx.clone(), ui_rx, theme.theme, mouse)
        .with_wake(wake)
        .with_chrome(ChromeOptions {
            headless: config.ui.headless,
            logoless: config.ui.logoless,
            crumbsless: config.ui.crumbsless,
        })
        .with_terminal_title(title)
        .with_read_only(config.read_only)
        .with_keys(keys.clone())
        .with_screen_dumps(paths::screen_dump_root_in(&env))
        .with_hotkeys(hotkeys)
        .with_clipboard(Box::new(SystemClipboard::from_env(Box::new(
            std::io::stdout(),
        ))));
    let mut app = App::new(Box::new(root))
        .with_mouse(mouse)
        .with_fps(config.k9rs.fps);
    let _ = wake_tx.set(app.action_sender());
    if let Some(w) = theme.warning {
        let _ = app.action_sender().send(k9rs_core::Action::Error(w));
    }
    let mut controller = AppController::new(ccfg, ui_tx, app.action_sender());
    controller.set_runtime(Runtime {
        suspend: std::sync::Arc::new(Retitle::new(
            TuiSuspend(app.suspender()),
            current_title,
            stdout,
        )),
        plugins: std::sync::Arc::new(plugin_set),
        keys,
        ..Runtime::default()
    });
    if !conflicts.is_empty() {
        let _ = app.action_sender().send(k9rs_core::Action::Error(format!(
            "plugin skipped, its key is built in: {} (add `override: true` to use it; see :warnings)",
            conflicts.join(", ")
        )));
    }
    if !hotkey_problems.is_empty() {
        let _ = app.action_sender().send(k9rs_core::Action::Error(format!(
            "hotkeys not bound: {}",
            hotkey_problems.join(", ")
        )));
    }
    controller.watch_kubeconfigs(ctl_tx.clone());
    let task = tokio::spawn(controller.run(ctl_rx));
    let _ = ctl_tx.send(CtlMsg::Start);
    let result = app.run(&mut tui).await;
    task.abort();
    terminal::restore().wrap_err("cannot restore the terminal")?;
    result.wrap_err("event loop failed")
}
