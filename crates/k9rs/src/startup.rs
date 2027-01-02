//! Startup: config, first-run import, kubeconfig discovery, wiring and the main loop.

use std::cell::RefCell;
use std::rc::Rc;

use color_eyre::eyre::{Result, WrapErr, eyre};
use k9rs_config::import::{self, ImportPlan, ItemKind};
use k9rs_config::migrate::migrate_legacy;
use k9rs_config::state::StateFile;
use k9rs_config::{CliOverrides, Env, K9rsConfig, paths};
use k9rs_kube::Kubeconfigs;
use k9rs_tui::{App, ColorMode, terminal};
use std::io::Write as _;

use crate::actions::{Runtime, TuiSuspend};
use crate::cli::{Cli, ImportArgs};
use crate::clipboard::SystemClipboard;
use crate::command::NsArg;
use crate::config_errors::Problem;
use crate::controller::{AppController, AppState, ConfigSource, ControllerConfig};
use crate::drafts::Drafts;
use crate::import_ui::{Decision, ImportPreview, Outcome};
use crate::keys;
use crate::msg::CtlMsg;
use crate::prefs::Prefs;
use crate::root::Root;
use crate::shell::ExecSettings;
use crate::terminal_title::{Retitle, TerminalTitle};
use crate::theme_setup::ThemeSource;
use crate::user_config;

/// Load the kubeconfigs named by `files` (empty: `$KUBECONFIG` or
/// `~/.kube/config`). Files named on the command line must all load; of the
/// `k9rs.kubeconfigs` list, a broken extra file is skipped
/// (see [`kubeconfig_problems`]).
pub(crate) fn load_kubeconfigs(
    files: &[String],
    from_cli: bool,
) -> k9rs_kube::error::Result<Kubeconfigs> {
    if files.is_empty() {
        Kubeconfigs::from_env()
    } else if from_cli {
        Kubeconfigs::load(files)
    } else {
        Kubeconfigs::load_skipping_broken(files)
    }
}

/// The `:warnings` entries for kubeconfigs that were skipped.
pub(crate) fn kubeconfig_problems(kubeconfigs: &Kubeconfigs) -> Vec<Problem> {
    kubeconfigs
        .skipped()
        .iter()
        .map(|s| {
            Problem::new(
                s.path.display().to_string(),
                format!("skipped: {}", s.error),
            )
        })
        .collect()
}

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
    for backup in &r.backups {
        eprintln!("  replaced a file; the old one is {}", backup.display());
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
    interactive_import(&plan).await.map(drop)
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
    let selection = import::update_selection(plan, lock.as_ref());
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

/// Show the preview and apply what is chosen. `true` if the user answered
/// (import or skip) rather than killing the screen.
async fn interactive_import(plan: &ImportPlan) -> Result<bool> {
    let outcome: Outcome = Rc::new(RefCell::new(None));
    let mut tui = terminal::init().wrap_err("cannot initialise the terminal")?;
    let mut app = App::new(Box::new(ImportPreview::new(plan, outcome.clone())));
    let result = app.run(&mut tui).await;
    terminal::restore().wrap_err("cannot restore the terminal")?;
    result.wrap_err("import preview failed")?;
    let decision = outcome.borrow().clone();
    let answered = decision.is_some();
    if let Some(Decision::Import(sel)) = decision {
        report(&import::apply_import(plan, &sel));
    }
    Ok(answered)
}

/// The first start: offer to import a k9s setup. Without one there is nothing
/// to offer (kubeconfigs are read where kubectl reads them anyway). Whatever
/// the answer, it is not asked again.
async fn first_run_import(env: &Env) -> Result<()> {
    let p = plan(env);
    if !p.items.iter().any(|i| i.kind != ItemKind::Kubeconfig) {
        return Ok(());
    }
    if interactive_import(&p).await?
        && let Err(e) = import::mark_skipped(&p.dest_config_dir)
    {
        tracing::warn!("cannot record that the import was offered: {e}");
    }
    Ok(())
}

/// What start-up reads before anything touches the terminal, shared by the
/// TUI and the headless modes.
pub(crate) struct Prepared {
    /// `config.yaml` with the command line applied.
    pub config: K9rsConfig,
    /// The controller's settings, without the companion files.
    pub ccfg: ControllerConfig,
    /// The key bindings.
    pub keys: std::sync::Arc<keys::Keys>,
    /// Problems found so far.
    pub problems: Vec<Problem>,
}

/// Apply the command line to `loaded`, read the kubeconfigs and the settings
/// that follow from both. Writes nothing.
pub(crate) fn prepare(cli: &Cli, env: &Env, loaded: k9rs_config::LoadOutcome) -> Result<Prepared> {
    for w in &loaded.warnings {
        tracing::warn!("config: {w:?}");
    }
    let mut problems: Vec<Problem> = loaded.warnings.iter().map(Problem::from_warning).collect();
    let mut config = loaded.config;
    let overrides = CliOverrides {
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
    };
    config.apply_cli(&overrides);

    let config_dir = paths::config_dir_in(env);
    let (keys, key_problems) = keys::load_configured(&config.k9rs.keymap, config_dir.as_deref());

    let from_cli = !cli.kubeconfig.is_empty();
    let kubeconfigs = load_kubeconfigs(config.kubeconfig_files(env, from_cli), from_cli)
        .wrap_err("cannot load kubeconfig")?;

    let namespace = if cli.all_namespaces {
        Some(NsArg::All)
    } else {
        cli.namespace.as_deref().map(NsArg::parse)
    };
    let mut ccfg = ControllerConfig::new(kubeconfigs);
    ccfg.context.clone_from(&cli.context);
    ccfg.namespace = namespace;
    ccfg.state = AppState {
        read_only: config.read_only,
    };
    ccfg.cli_read_only = cli.readonly;
    // Per-context settings are added on connecting (`connect_options`).
    ccfg.connect.tls = k9rs_kube::TlsOptions {
        allow_v1_client_cert: cli.allow_v1_client_cert,
        no_tls_resumption: cli.no_tls_resumption,
        trust_exact_server_cert: false,
    };
    ccfg.state_path = StateFile::path_in(env);
    ccfg.cache_dir = paths::state_dir_in(env).map(|d| d.join("discovery"));

    ccfg.exec = std::sync::Arc::new(ExecSettings {
        legacy_exec: cli.legacy_exec,
        forwards_path: ccfg.state_path.clone(),
        ..ExecSettings::default()
    });
    // Before `apply_config`, which looks at what the command line overrides.
    ccfg.source = Some(ConfigSource {
        env: env.clone(),
        cli: overrides,
    });
    problems.extend(ccfg.apply_config(&config, loaded.path.as_deref()));
    problems.extend(key_problems.iter().cloned());
    ccfg.key_problems = key_problems;
    Ok(Prepared {
        config,
        ccfg,
        keys,
        problems,
    })
}

/// Run the application.
pub async fn run(cli: Cli) -> Result<()> {
    let env = Env::from_process();
    migrate(&env);
    let mut loaded = K9rsConfig::load(&env);
    if loaded.first_run && !cli.no_import {
        first_run_import(&env).await?;
        loaded = K9rsConfig::load(&env);
    }
    let Prepared {
        config,
        mut ccfg,
        keys,
        mut problems,
    } = prepare(&cli, &env, loaded)?;
    let config_dir = paths::config_dir_in(&env);
    let drafts = Drafts::new(paths::state_dir_in(&env).map(|d| d.join("drafts")));
    let themes = ThemeSource {
        config_dir: config_dir.clone(),
        config_skin: config.ui.skin.clone(),
        forced: cli.skin.is_some(),
        mode: ColorMode::detect(),
        invert: config.ui.invert,
        rules: config.k9rs.skins.clone(),
    };
    let context = cli
        .context
        .clone()
        .or_else(|| ccfg.kubeconfigs.current_context().map(str::to_owned))
        .unwrap_or_default();
    let cluster = ccfg.kubeconfigs.context(&context).map(|c| c.cluster);
    let theme = themes.for_context(cluster.as_deref().unwrap_or_default(), &context);
    ccfg.themes = Some(themes);
    ccfg.config_dir.clone_from(&config_dir);
    ccfg.theme = theme.theme.clone();
    let user = user_config::load(
        config_dir.as_deref(),
        cluster.as_deref().map(|c| (c, context.as_str())),
        &keys,
    );
    let announcements = user.announcements.clone();
    let hotkeys = user.hotkeys.clone();
    let plugin_set = user.plugins.clone();
    if let Some(w) = &theme.warning {
        problems.push(Problem::new("skin", w.clone()));
    }
    problems.extend(kubeconfig_problems(&ccfg.kubeconfigs));
    ccfg.problems = problems;
    ccfg.apply_user_settings(user);
    ccfg.reload_user_files = true;

    let mouse = config.ui.enable_mouse;
    // Before raw mode, so that `kill` never leaves the terminal in it.
    crate::signals::install();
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
        .with_prefs(Prefs::new(&config.k9s, ""))
        .with_terminal_title(title)
        .with_read_only(config.read_only)
        .with_keys(keys.clone())
        .with_screen_dumps(env.clone())
        .with_hotkeys(hotkeys)
        .with_clipboard(Box::new(SystemClipboard::from_env(Box::new(
            std::io::stdout(),
        ))));
    let mut app = App::new(Box::new(root))
        .with_mouse(mouse)
        .with_fps(config.k9rs.fps)
        .with_no_exit_on_ctrl_c(config.no_exit_on_ctrl_c);
    let _ = wake_tx.set(app.action_sender());
    ccfg.tuner = Some(app.tuner());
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
        plugins: plugin_set,
        keys,
        drafts,
        ..Runtime::default()
    });
    for text in announcements {
        let _ = app.action_sender().send(k9rs_core::Action::Error(text));
    }
    controller.watch_kubeconfigs(ctl_tx.clone());
    controller.watch_config(ctl_tx.clone());
    let task = tokio::spawn(controller.run(ctl_rx));
    let _ = ctl_tx.send(CtlMsg::Start);
    let result = app.run(&mut tui).await;
    task.abort();
    terminal::restore().wrap_err("cannot restore the terminal")?;
    result.wrap_err("event loop failed")
}
