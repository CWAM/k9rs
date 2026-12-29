//! The active namespace: remembering it, choosing it and the keys for it.

use k9rs_core::{Action, Key, KeyCode, Scope};
use k9rs_tui::Selection;
use k9rs_tui::chrome::Rbac;

use super::extras::Extra;
use super::{AppController, Special};
use crate::actions::ViewCtx;
use crate::command::NsArg;
use crate::drill::RowFilter;
use crate::multi::Namespaces;
use crate::nsstate;

impl AppController {
    pub(super) fn state_key(&self, cluster: &str, context: &str) -> String {
        format!("{cluster}/{context}")
    }

    pub(super) fn persisted_namespace(&self, cluster: &str, context: &str) -> Option<Namespaces> {
        let path = self.cfg.state_path.as_ref()?;
        nsstate::load(path, cluster, context).map(|ns| NsArg::parse(&ns).into())
    }

    fn persist_namespace(&self) {
        let (Some(path), Some(live)) = (&self.cfg.state_path, &self.live) else {
            return;
        };
        if let Err(e) = nsstate::save(path, &live.cluster, &live.context, self.ns_label()) {
            tracing::warn!(error = %e, "cannot persist namespace");
        }
    }

    pub(super) fn ns_label(&self) -> String {
        self.active().label()
    }

    /// Make `ns` the active namespace: persisted, and remembered as a favourite.
    pub(super) fn use_namespace(&mut self, ns: Scope) {
        self.use_active(ns.into());
    }

    pub(super) fn use_active(&mut self, ns: Namespaces) {
        self.set_active(ns);
        if let Scope::Namespace(n) = &self.namespace {
            self.favorites.visit(n);
        }
        self.metrics_fallback(&Scope::AllNamespaces.into());
        self.persist_namespace();
    }

    /// Where pod usage is asked for when RBAC refuses it cluster-wide: the
    /// namespaces chosen in `asked`, else the default one and the favourites.
    pub(super) fn metrics_fallback(&self, asked: &Namespaces) {
        let Some(live) = &self.live else { return };
        live.metrics
            .set_fallback_namespaces(crate::degraded::candidates(
                asked,
                live.session.default_namespace(),
                &self.favorites.keys(),
            ));
    }

    /// `w` (k9s): all of the top table's kind in the row's namespace, on a
    /// fresh stack.
    pub(super) fn warp(&mut self, namespace: String) {
        let Some(top) = self.views.last() else { return };
        if top.special != Special::None || top.containers_of.is_some() {
            return;
        }
        let gvr = top.gvr.clone();
        if !self.namespaced(&gvr) {
            return;
        }
        let scope = Scope::Namespace(namespace);
        self.use_namespace(scope.clone());
        self.reset_views();
        self.open_table(gvr, scope, RowFilter::None, None, None);
    }

    pub(super) fn set_namespace(&mut self, ns: NsArg) {
        self.use_active(ns.into());
        self.send_header(Rbac::Unknown);
        self.act(Action::Status(format!("namespace: {}", self.ns_label())));
        self.reopen_top(|_| {});
    }

    /// Is `key` one of the namespace keys (`0` all, `1`..`9` favourites) on a
    /// namespaced resource table?
    pub(super) fn namespace_key(
        &self,
        ctx: &ViewCtx,
        key: Key,
        selection: &Selection,
    ) -> Option<NsArg> {
        let top = self.views.last()?;
        let releases = matches!(
            top.extra,
            Extra::Helm {
                page: crate::helm_view::Page::Releases,
                ..
            }
        );
        let mixed = top.special == Special::Mixed;
        let namespaced = mixed || (ctx.plain || releases) && self.namespaced(&top.gvr);
        let taken = || {
            let overrides = self.svc.override_keys(ctx);
            let selected = selection.key.as_ref();
            crate::actions::overridden(&overrides, &ctx.view_gvr, selected, key)
        };
        if !namespaced || key.ctrl || key.alt || taken() {
            return None;
        }
        let KeyCode::Char(c) = key.code else {
            return None;
        };
        match c.to_digit(10)? {
            0 => Some(NsArg::All),
            n => self
                .favorites
                .keys()
                .into_iter()
                .nth(usize::try_from(n - 1).ok()?)
                .map(NsArg::Named),
        }
    }
}
