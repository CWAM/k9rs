//! What the user's files configure: hot keys, custom jumps and the kubectl
//! context.

use std::sync::Arc;

use k9rs_config::k9s::Jump;
use k9rs_core::Action;
use serde_json::Value;

use super::{AppController, ControllerConfig};
use crate::command::{self, Command, NsArg};
use crate::drill::RowFilter;
use crate::jumps;
use crate::msg::UiCmd;
use crate::user_config::{self, UserSettings};

impl ControllerConfig {
    /// Take over what the companion files say.
    pub fn apply_user_settings(&mut self, user: UserSettings) {
        self.aliases = user.aliases;
        self.registry = user.registry;
        self.sorts = user.sorts;
        self.hotkeys = user.hotkeys;
        self.jumps = user.jumps;
        self.user_problems = user.problems;
    }
}

impl AppController {
    /// Read the companion files for the connected context, so that its own
    /// `aliases.yaml`, `hotkeys.yaml` and `plugins.yaml` apply.
    pub(super) fn load_user_files(&mut self, cluster: &str, context: &str) {
        if !self.cfg.reload_user_files {
            return;
        }
        let user = user_config::load(
            self.cfg.config_dir.as_deref(),
            Some((cluster, context)),
            &self.svc.keys(),
        );
        let changed = user.problems != self.cfg.user_problems;
        self.svc.set_plugins(user.plugins.clone());
        self.ui(UiCmd::Hotkeys(user.hotkeys.clone()));
        let announcements = user.announcements.clone();
        self.cfg.apply_user_settings(user);
        self.problems = [self.cfg.problems.clone(), self.cfg.user_problems.clone()].concat();
        // The same files as before have been announced already.
        if changed {
            self.flash_problems();
            for text in announcements {
                self.err(text);
            }
        }
    }

    /// Run a hot key's command. Without `keepHistory` the views below are
    /// closed first, as in k9s.
    pub(super) async fn run_hotkey(&mut self, line: &str, keep_history: bool) {
        if !keep_history && self.live.is_some() && self.opens_view(line) {
            self.svc.reset();
            for v in self.views.drain(..) {
                self.filters.remove(&v.view_gvr);
            }
            self.pick = None;
            self.pipe.forget();
            self.cancel_compare();
            self.ui(UiCmd::ResetAll);
        }
        self.command(line).await;
        if self.views.is_empty() && self.live.is_some() {
            self.command("pods").await;
        }
    }

    /// Will `line` push a view? (A context switch clears the stack itself.)
    fn opens_view(&self, line: &str) -> bool {
        match command::parse(line) {
            Some(
                Command::Help
                | Command::Aliases
                | Command::PortForwards
                | Command::Pulses(_)
                | Command::Capacity(_)
                | Command::Logs(_)
                | Command::Crd
                | Command::History
                | Command::Explain(_)
                | Command::Ctx(None)
                | Command::Ns(None),
            ) => true,
            Some(Command::Warnings) => !self.problems.is_empty(),
            Some(Command::Xray { kind, .. }) => self.resolve(&kind).is_some(),
            Some(Command::Resource(r)) => {
                r.context.is_none()
                    && (crate::helm_view::is_helm_alias(&r.resource)
                        || self.resolve(&r.resource).is_some()
                        || r.resource.contains(',')
                        || self.view_names().contains(&r.resource))
            }
            _ => false,
        }
    }

    /// Enter on a kind with a `jumps.yaml` rule.
    pub(super) async fn jump(&mut self, rule: &Jump, source: &Value) {
        let target = match jumps::resolve(rule, source) {
            Ok(t) => t,
            Err(e) => {
                self.err(format!("custom jump failed: {e}"));
                return;
            }
        };
        let filter = RowFilter::Selectors {
            labels: target.labels,
            fields: target.fields,
        };
        let ns = target.namespace.map_or(NsArg::All, NsArg::Named);
        self.open_alias(&target.resource, Some(ns), Some(filter), None, None)
            .await;
    }

    /// Take over the files as just written, so that the kubeconfig watch sees
    /// nothing new in our own write. Anything else that changed meanwhile is
    /// left for it to act on.
    fn adopt_own_write(&mut self, context: &str) {
        let Ok(new) = self.cfg.kubeconfigs.reload() else {
            return;
        };
        let old = &self.cfg.kubeconfigs;
        if new.contexts() == old.contexts() && new.fingerprint(context) == old.fingerprint(context)
        {
            self.cfg.kubeconfigs = Arc::new(new);
        }
    }

    /// `k9rs.sync_kubectl_context`: make `kubectl` follow a context switch.
    pub(super) fn sync_kubectl_context(&mut self, context: &str) {
        if !self.cfg.sync_kubectl_context || self.live.is_none() {
            return;
        }
        let done =
            k9rs_config::kubectl::set_current_context(self.cfg.kubeconfigs.sources(), context);
        self.adopt_own_write(context);
        match done {
            Ok(done) => match done.shadowed_by {
                Some(first) => self.err(format!(
                    "current-context set in {}, but kubectl uses the one in {}",
                    done.path.display(),
                    first.display()
                )),
                None => self.act(Action::Status(format!(
                    "kubectl context is now {context} ({})",
                    done.path.display()
                ))),
            },
            Err(e) => self.err(format!("kubectl context not changed: {e}")),
        }
    }
}
