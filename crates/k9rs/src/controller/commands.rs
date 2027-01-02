//! `:` commands: parsing one and working out the resource it names.

use std::sync::Arc;

use k9rs_core::{Action, Gvr, Scope};
use k9rs_resources::Descriptor;

use super::AppController;
use crate::command;
use crate::command::{Command, NsArg, ResourceCmd};
use crate::drill::RowFilter;
use crate::history::Target;
use crate::msg::{Intent, UiCmd};
use crate::multi::Namespaces;

impl AppController {
    // -------------------------------------------------------------- commands

    pub(super) fn command(&mut self, line: &str) {
        let expanded = match command::expand_aliases(line, &self.cfg.aliases) {
            Ok(expanded) => expanded,
            Err(e) => return self.err(e),
        };
        let Some(cmd) = command::parse(&expanded) else {
            return;
        };
        // A resource typed while a context is still being reached (`:ctx prod`,
        // then `:deploy` at once) waits for it, and is expanded with its
        // aliases then. It once said "not connected" and was lost.
        if let Command::Resource(r) = &cmd
            && r.context.is_none()
            && self.live.is_none()
            && let Some(arrival) = &mut self.connecting
        {
            arrival.typed = Some(line.to_owned());
            let status = format!(":{} opens once connected", line.trim());
            return self.act(Action::Status(status));
        }
        // Views without their own history target are reopened by their command.
        let depth = self.views.len();
        self.rerun = (cmd.opens() == command::Opens::Rerun).then(|| line.to_owned());
        match cmd {
            Command::Quit => self.act(Action::Quit),
            Command::Layout { op, then } => self.ui(UiCmd::Layout { op, then }),
            Command::Warnings => self.push_warnings(),
            Command::ReadOnly(arg) => self.read_only_command(arg),
            Command::Help => self.push_help(),
            Command::Aliases => self.push_aliases(),
            Command::PortForwards => self.push_forwards(),
            Command::Pulses(ns) => self.open_pulses(ns),
            Command::Capacity(ns) => self.open_capacity(ns),
            Command::Pipe => self.ask_pipe(),
            Command::Jaq => self.ask_jaq(),
            Command::AllContainers => self.toggle_all_containers(),
            Command::Logs(logs) => self.open_matching_logs(logs),
            Command::Crd => {
                self.open_alias("customresourcedefinitions", None, None, None, None);
            }
            Command::Ctx(None) => self.push_contexts(),
            Command::Ctx(Some(name)) => self.switch_context(&name, None),
            Command::Pin(name) => self.pin_context(name),
            Command::Unpin(name) => self.unpin_context(name),
            Command::Ns(None) => {
                self.open_alias("namespaces", None, None, None, None);
            }
            Command::Ns(Some(ns)) => self.set_namespace(ns),
            Command::Resource(r) => self.resource_command(r),
            Command::Xray { kind, namespace } => self.open_xray(&kind, namespace),
            Command::Diff(d) => self.open_diff(d),
            Command::Explain(target) => self.explain_command(target.as_deref()),
            Command::Why => self.queue_row(Intent::Why, "why"),
            Command::Timeline => self.queue_row(Intent::Timeline, "timeline"),
            Command::History => self.push_history(),
            Command::Workflow { verb, args } => self.workflow(verb, &args),
            Command::Invalid(usage) => self.err(usage),
        }
        // Unless the view waits for an access review, which then records it.
        if let Some(line) = self.rerun.take()
            && self.views.len() > depth
        {
            let scope = self.active();
            self.record(Target::Command(line), scope);
        }
    }

    /// `:create`, `:apply`, `:cp`.
    fn workflow(&mut self, verb: &str, args: &str) {
        let Some(live) = &self.live else {
            return self.err("not connected");
        };
        let namespace = match self.active() {
            Namespaces::One(Scope::Namespace(n)) => n,
            _ => live.session.default_namespace().to_owned(),
        };
        let current = self.view_ctx().filter(|c| c.plain).map(|c| c.gvr);
        let env = crate::create::CmdEnv {
            client: live.session.client().clone(),
            discovery: live.discovery.clone(),
            access: live.access.clone(),
            read_only: self.state.read_only,
            namespace,
            current,
            context: live.context.clone(),
        };
        let (io, rt) = self.svc.flow();
        crate::create::command(env, rt, io, verb, args);
    }

    fn resource_command(&mut self, r: ResourceCmd) {
        if let Some(ctx) = r.context.clone() {
            let mut again = r;
            again.context = None;
            self.switch_context(&ctx, Some(again));
            return;
        }
        self.open_resource_cmd(r);
    }

    pub(super) fn open_resource_cmd(&mut self, r: ResourceCmd) {
        if crate::helm_view::is_helm_alias(&r.resource) {
            self.open_helm(r);
            return;
        }
        let ns = r.namespace.clone();
        if self.open_kinds(&r.resource, ns.clone(), r.filter.clone()) {
            return;
        }
        let filter = match r.fields.clone() {
            Some(fields) => RowFilter::Selectors {
                labels: r.selector.clone().unwrap_or_default(),
                fields,
            },
            None => r
                .selector
                .clone()
                .map_or(RowFilter::None, RowFilter::Labels),
        };
        self.open_alias(&r.resource, ns, Some(filter), None, r.filter.clone());
    }

    pub(super) fn resolve(&self, input: &str) -> Option<Gvr> {
        let live = self.live.as_ref()?;
        let expanded = command::expand_aliases(input, &self.cfg.aliases).ok()?;
        expanded
            .split_whitespace()
            .next()
            .and_then(|target| live.discovery.resolve(target))
            .or_else(|| live.discovery.resolve(input))
    }

    pub(super) fn open_alias(
        &mut self,
        alias: &str,
        ns: Option<NsArg>,
        filter: Option<RowFilter>,
        containers_of: Option<(String, String)>,
        text_filter: Option<String>,
    ) {
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return;
        }
        let Some(gvr) = self.resolve(alias) else {
            self.err(format!("unknown resource {alias:?} (try :aliases)"));
            return;
        };
        let scope = self.scope_for(&gvr, ns);
        self.restrict_then(gvr.clone(), scope, move |c, scope| {
            let filter = filter.unwrap_or_default();
            c.open_table(gvr, scope, filter, containers_of, text_filter);
        });
    }

    pub(super) fn namespaced(&self, gvr: &Gvr) -> bool {
        self.live
            .as_ref()
            .and_then(|l| l.discovery.get(gvr).map(|i| i.namespaced))
            .or_else(|| self.cfg.registry.get(gvr).map(|d| d.namespaced))
            .unwrap_or(true)
    }

    pub(super) fn scope_for(&self, gvr: &Gvr, ns: Option<NsArg>) -> Namespaces {
        if !self.namespaced(gvr) {
            return Scope::Cluster.into();
        }
        ns.map_or_else(|| self.active(), Namespaces::from)
    }

    pub(super) fn descriptor(&self, gvr: &Gvr) -> Option<Arc<Descriptor>> {
        let reg = &self.cfg.registry;
        reg.get(gvr)
            .or_else(|| {
                reg.iter()
                    .find(|d| d.gvr.group == gvr.group && d.gvr.resource == gvr.resource)
            })
            .map(|d| Arc::new(d.clone()))
    }
}
