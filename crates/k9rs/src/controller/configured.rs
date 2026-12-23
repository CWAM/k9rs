//! What the user's files configure: hot keys, custom jumps and the kubectl
//! context.

use std::sync::Arc;

use k9rs_config::k9s::Jump;
use k9rs_core::Action;
use serde_json::Value;

use super::AppController;
use crate::command::{self, Command, NsArg};
use crate::drill::RowFilter;
use crate::jumps;
use crate::msg::UiCmd;

impl AppController {
    /// Run a hot key's command. Without `keepHistory` the views below are
    /// closed first, as in k9s.
    pub(super) async fn run_hotkey(&mut self, line: &str, keep_history: bool) {
        if !keep_history && self.live.is_some() && self.opens_view(line) {
            self.svc.reset();
            self.views.clear();
            self.filters.clear();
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
                | Command::Crd
                | Command::History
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
