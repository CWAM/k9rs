//! The settings that act while k9rs runs: preferences, the remembered view,
//! live refresh and re-reading the config files.

use std::path::Path;
use std::time::Duration;

use k9rs_config::{CliOverrides, Env, K9rsConfig, paths};
use k9rs_core::{Action, Related};
use k9rs_kube::fetch;
use k9rs_tui::LiveOptions;

use super::{AppController, ControllerConfig};
use crate::command::{self, Command};
use crate::config_errors::Problem;
use crate::msg::{CtlMsg, Intent, UiCmd};
use crate::prefs::{self, Prefs};
use crate::{cluster, kubeconfig_watch, nsstate};

/// What `config.yaml` is layered from.
#[derive(Debug, Clone)]
pub struct ConfigSource {
    /// The process environment.
    pub env: Env,
    /// Command-line overrides.
    pub cli: CliOverrides,
}

impl ControllerConfig {
    /// Take over the parsed `config.yaml` (read from `file`). Returns what it
    /// asks for that k9rs does not do.
    pub fn apply_config(&mut self, config: &K9rsConfig, file: Option<&Path>) -> Vec<Problem> {
        k9rs_resources::funcs::set_extra_gpu_resources(prefs::gpu_resources(config));
        self.settings = config.k9s.clone();
        self.initial_explicit = !config.default_view.is_empty();
        if self.initial_explicit {
            self.initial_command.clone_from(&config.default_view);
        }
        self.views.clone_from(&config.k9rs.views);
        self.default_filters
            .clone_from(&config.k9rs.default_filters);
        self.logger = config.logger.clone();
        self.logs = config.k9rs.logs.clone();
        self.sparklines = config.k9rs.sparklines;
        self.kubeconfig_files = match &self.source {
            Some(s) => config
                .kubeconfig_files(&s.env, s.cli.kubeconfigs.is_some())
                .to_vec(),
            None => config.k9rs.kubeconfigs.clone(),
        };
        let refresh = self.source.as_ref().and_then(|s| s.cli.refresh_rate);
        // k9rs watches, so there is no view to refresh: `--refresh` paces the
        // one thing that is polled.
        self.metrics_interval = match refresh.filter(|r| r.is_finite() && *r > 0.0) {
            Some(secs) => Duration::from_secs_f32(secs.clamp(1.0, 3600.0)),
            None => Duration::from_secs(u64::from(config.k9rs.metrics_interval_secs.max(1))),
        };
        self.restore_tabs = config.k9rs.restore_tabs;
        self.options = LiveOptions {
            fps: config.k9rs.fps,
            mouse: config.ui.enable_mouse,
            no_exit_on_ctrl_c: config.no_exit_on_ctrl_c,
        };
        self.sync_kubectl_context = config.k9rs.sync_kubectl_context;
        self.allow_read_only_override = config.k9rs.allow_read_only_override;
        if let Some(timeout) = prefs::api_timeout(config) {
            self.connect.timeout = timeout;
            self.connect.request_timeout = Some(timeout);
        }
        let mut exec = (*self.exec).clone();
        exec.shell_pod.clone_from(&config.shell_pod);
        exec.port_forward_address
            .clone_from(&config.port_forward_address);
        exec.debug_image.clone_from(&config.k9rs.debug.image);
        let secs = config.k9rs.node_shell.deadline_secs;
        exec.node_shell_deadline = (secs > 0).then(|| Duration::from_secs(secs.into()));
        exec.restore_port_forwards = config.k9rs.restore_port_forwards;
        self.exec = std::sync::Arc::new(exec);
        prefs::unsupported(config, file)
    }

    /// Where saved logs of `context` (`cluster`, `context`) go.
    pub(super) fn dump_dir(&self, context: Option<(&str, &str)>) -> Option<std::path::PathBuf> {
        let env = &self.source.as_ref()?.env;
        Some(paths::screen_dump_dir(
            env,
            &self.settings.screen_dump_dir,
            context,
        ))
    }
}

impl AppController {
    /// The preferences in effect, to the TUI.
    /// Frame rate, mouse and Ctrl-C, which the running UI can take over.
    fn send_options(&mut self) {
        if let Some(tuner) = &self.cfg.tuner {
            tuner.set(self.cfg.options);
        }
        self.ui(UiCmd::Mouse(self.cfg.options.mouse));
    }

    pub(super) fn send_prefs(&mut self) {
        let prefs = Prefs::new(&self.cfg.settings, &self.context_logo);
        self.ui(UiCmd::Prefs(prefs));
        let live = self.cfg.settings.live_view_auto_refresh;
        if live != self.live_refresh.is_some() {
            self.live_refresh = live.then(|| {
                let every =
                    Duration::from_secs_f32(self.cfg.settings.refresh_rate.clamp(1.0, 60.0));
                let mut i = tokio::time::interval(every);
                i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                i
            });
        }
    }

    /// Fetch the objects of the YAML and describe views on screen again.
    pub(super) fn refresh_live_detail(&mut self) {
        let home = self.current_pane();
        for id in self.visible_panes() {
            if self.switch_pane(id) {
                self.refresh_top_detail();
            }
        }
        self.switch_pane(home);
    }

    fn refresh_top_detail(&mut self) {
        let Some(live) = &self.live else { return };
        let Some(top) = self.views.last() else { return };
        let Some(detail) = &top.detail else { return };
        if !matches!(top.extra, super::Extra::None) {
            return;
        }
        let text = |p: &str| detail.obj.pointer(p).and_then(serde_json::Value::as_str);
        let Some(name) = text("/metadata/name").map(str::to_owned) else {
            return;
        };
        let namespace = text("/metadata/namespace").map(str::to_owned);
        let client = live.session.client().clone();
        let gvr = top.gvr.clone();
        let kind = live.discovery.get(&gvr).map(|i| i.kind.clone());
        let describe = detail.intent == Intent::Describe;
        let get = async move {
            let ns = namespace.as_deref();
            let obj = cluster::fetch_object(&client, &gvr, ns, &name).await.ok()?;
            let related = if describe {
                fetch::describe_related(&client, &gvr, kind.as_deref(), &obj).await
            } else {
                Related::default()
            };
            Some((obj, related))
        };
        self.refresh(get, |c, got| {
            Box::pin(async move {
                // A vanished object keeps its last state on screen.
                let Some((obj, related)) = got else { return };
                let Some(top) = c.views.last_mut() else {
                    return;
                };
                if !matches!(top.extra, super::Extra::None) {
                    return;
                }
                let Some(detail) = &mut top.detail else {
                    return;
                };
                if obj == detail.obj && related == detail.related {
                    return;
                }
                detail.obj = obj;
                detail.related = related;
                c.refresh_detail();
            })
        });
    }

    /// Keep the view a `:command` opened, to start there next time.
    pub(super) fn remember_view(&self, command: &str) {
        let (Some(path), Some(live)) = (&self.cfg.state_path, &self.live) else {
            return;
        };
        let Some(Command::Resource(r)) = command::parse(command) else {
            return;
        };
        if r.context.is_some() || self.resolve(&r.resource).is_none() {
            return;
        }
        if let Err(e) = nsstate::save_view(path, &live.cluster, &live.context, &r.resource) {
            tracing::warn!(error = %e, "cannot persist the view");
        }
    }

    /// The view to open on the connected context: the one last open, else the
    /// context config's `view.active`.
    pub(super) fn last_view(&self) -> Option<String> {
        let live = self.live.as_ref()?;
        self.cfg
            .state_path
            .as_deref()
            .and_then(|p| nsstate::load_view(p, &live.cluster, &live.context))
            .or_else(|| Some(self.context_view.clone()).filter(|v| !v.is_empty()))
    }

    /// `ui.reactive`: tell the controller when a config file changes.
    pub fn watch_config(&mut self, tx: tokio::sync::mpsc::UnboundedSender<CtlMsg>) {
        let Some(dir) = self.cfg.config_dir.clone() else {
            return;
        };
        if !self.cfg.settings.ui.reactive {
            return;
        }
        // Globs name the directories to watch; the context files have theirs.
        let mut inputs = vec![
            dir.join("config.yaml"),
            dir.join("skins/*.yaml"),
            dir.join("plugins/*.yaml"),
            dir.join("views.yaml"),
            dir.join("keymap.yaml"),
            dir.join("aliases.yaml"),
            dir.join("hotkeys.yaml"),
            dir.join("jumps.yaml"),
        ];
        for c in self.cfg.kubeconfigs.contexts() {
            inputs.push(paths::context_config_path(&dir, &c.cluster, &c.name));
        }
        let changed = move || tx.send(CtlMsg::ConfigChanged).is_ok();
        match kubeconfig_watch::watch(&inputs, kubeconfig_watch::DEBOUNCE, changed) {
            Ok(w) => self.config_watcher = Some(w),
            Err(e) => tracing::warn!(error = %e, "config changes will not be noticed"),
        }
    }

    /// Read `config.yaml`, the companion files and the skin again.
    pub(super) async fn reload_config(&mut self) {
        let Some(source) = self.cfg.source.clone() else {
            return;
        };
        let loaded = K9rsConfig::load(&source.env);
        let mut problems: Vec<Problem> =
            loaded.warnings.iter().map(Problem::from_warning).collect();
        // A broken file (often half-written) changes nothing.
        let broken = loaded.warnings.iter().any(|w| w.skipped);
        let files = self.cfg.kubeconfig_files.clone();
        if !broken {
            let mut config = loaded.config;
            config.apply_cli(&source.cli);
            let read_only = self.cfg.state.read_only;
            problems.extend(self.cfg.apply_config(&config, loaded.path.as_deref()));
            self.reload_keys(&config.k9rs.keymap);
            self.cfg.state.read_only = config.read_only;
            if let Some(themes) = &mut self.cfg.themes {
                themes.config_skin.clone_from(&config.ui.skin);
                themes.invert = config.ui.invert;
                themes.rules.clone_from(&config.k9rs.skins);
            }
            // The context's file may have changed too; one that cannot be read
            // (often half-written) keeps what it said before.
            let context = match (&self.live, &self.cfg.config_dir) {
                (Some(l), Some(dir)) => {
                    k9rs_config::load_context_config(dir, &l.cluster, &l.context)
                        .map_or(self.context_read_only, |c| c.and_then(|c| c.read_only))
                }
                _ => self.context_read_only,
            };
            self.reload_read_only(read_only, context);
        }
        problems.extend(self.cfg.key_problems.iter().cloned());
        problems.extend(crate::startup::kubeconfig_problems(&self.cfg.kubeconfigs));
        let changed = problems != self.cfg.problems;
        self.cfg.problems = problems;
        self.problems = [self.cfg.problems.clone(), self.cfg.user_problems.clone()].concat();
        if changed {
            self.flash_problems();
        } else {
            self.act(Action::Status("configuration reloaded".into()));
        }
        let Some(live) = &self.live else {
            if files != self.cfg.kubeconfig_files {
                self.load_kubeconfig_list().await;
            }
            return;
        };
        let (cluster, context) = (live.cluster.clone(), live.context.clone());
        if let Some(dir) = &self.cfg.config_dir {
            let file = crate::theme_setup::context_config(dir, &cluster, &context);
            let file = file.unwrap_or_default();
            self.context_logo = file.logo;
        }
        let home = self.current_pane();
        let others = self.other_panes();
        let mut before = self.table_settings();
        for id in &others {
            self.switch_pane(*id);
            before.extend(self.table_settings());
        }
        self.switch_pane(home);
        self.load_user_files(&cluster, &context);
        self.apply_skin(&context);
        self.send_prefs();
        self.send_options();
        for id in others {
            self.switch_pane(id);
            self.reapply_tables(&before);
        }
        self.switch_pane(home);
        self.reapply_tables(&before);
        if let Some(live) = &self.live {
            live.metrics.set_interval(self.cfg.metrics_interval);
        }
        // Last: it may reconnect, closing the views just brought up to date.
        if files != self.cfg.kubeconfig_files {
            self.load_kubeconfig_list().await;
        }
    }
}
