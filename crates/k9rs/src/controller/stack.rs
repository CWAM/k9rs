//! The view stack: pushing, replacing, reopening and closing views.

use super::extras::Extra;
use super::{AppController, Special, ViewKind, ViewState};
use crate::history::Target;
use crate::live::TaskGuard;
use crate::msg::{UiCmd, ViewId};

impl AppController {
    /// Replace the top namespaced table by the same kind in the (new)
    /// namespace, then run `then`, which may wait for an access review.
    pub(super) fn reopen_top(&mut self, then: impl FnOnce(&mut Self) + Send + 'static) {
        let Some(top) = self.views.last() else {
            return then(self);
        };
        if matches!(
            top.extra,
            Extra::Helm {
                page: crate::helm_view::Page::Releases,
                ..
            }
        ) {
            let scope = self.active();
            self.replacing_next = true;
            self.open_helm_table_then(
                crate::helm_view::Page::Releases,
                scope,
                crate::helm_view::SharedHelm::default(),
                then,
            );
            return;
        }
        if let Some(Target::Mixed { title, kinds }) = top.loc.as_ref().map(|l| l.target.clone()) {
            let scope = self.active();
            self.replacing_next = true;
            self.open_mixed(title, kinds, scope, None, then);
            return;
        }
        if !matches!(top.kind, ViewKind::Table) || top.special != Special::None {
            return then(self);
        }
        let (gvr, containers) = (top.gvr.clone(), top.containers_of.clone());
        if containers.is_some() || !self.namespaced(&gvr) {
            return then(self);
        }
        let filter = self.row_filter(&top.view_gvr);
        let scope = self.active();
        self.replacing_next = true;
        self.restrict_then(gvr.clone(), scope, move |c, scope| {
            c.open_table(gvr, scope, filter, None, None);
            then(c);
        });
    }

    /// Close the top view, to open another in its place. The UI swaps them
    /// when the other one is pushed; [`Self::flush_replacing`] closes it if
    /// none is.
    pub(super) fn replace_top(&mut self) {
        self.flush_replacing();
        if let Some(v) = self.views.pop() {
            self.forget_view(&v);
            self.replacing = Some(v.id);
        }
    }

    /// Nothing took the place of the view [`Self::replace_top`] dropped.
    pub(super) fn flush_replacing(&mut self) {
        if let Some(id) = self.replacing.take() {
            self.ui(UiCmd::PopView(id));
        }
    }

    /// Show `view` and tell the UI to, with `push`. Every view goes through
    /// here: it gets the identity the two sides name it by.
    pub(super) fn push_view(&mut self, mut view: ViewState, push: UiCmd) {
        view.id = self.next_view;
        self.next_view += 1;
        let tag = UiCmd::Tag {
            id: view.id,
            under: self.top_id(),
            replaces: self.replacing.take(),
        };
        self.views.push(view);
        self.ui(tag);
        self.ui(push);
    }

    pub(super) fn top_id(&self) -> Option<ViewId> {
        self.views.last().map(|v| v.id)
    }

    /// Give the top view the task that feeds it.
    pub(super) fn set_task(&mut self, task: TaskGuard) {
        if let Some(top) = self.views.last_mut() {
            top.task = Some(task);
        }
    }

    /// Throw every view away.
    pub(super) fn reset_views(&mut self) {
        for v in std::mem::take(&mut self.views) {
            self.forget_view(&v);
        }
        self.replacing = None;
        self.ui(UiCmd::ResetAll);
    }

    /// Drop what is kept about a closed view.
    pub(super) fn forget_view(&mut self, v: &ViewState) {
        self.filters.remove(&v.view_gvr);
        self.restrictions.remove(&v.view_gvr);
    }

    /// The user closed `closed`: they go, with whatever was put on them since.
    pub(super) fn views_closed(&mut self, closed: &[ViewId]) {
        if let Some(at) = self.views.iter().position(|v| closed.contains(&v.id)) {
            for v in self.views.split_off(at.max(1)) {
                self.forget_view(&v);
            }
        }
        self.closed_views();
        self.recheck_limits();
    }
}
