//! `shift-y` / `:why` and `shift-t` / `:timeline` on the selected row, and
//! Enter on a why line that names another object.

// Ideas from sofka (https://github.com/nklmilojevic/sofka, src/explain.rs and
// src/timeline.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

use k9rs_core::{Gvr, ObjectKey, Scope};
use k9rs_resources::timeline::TimelineKey;
use k9rs_tui::FindingsView;
use serde_json::Value;
use tokio::sync::mpsc::unbounded_channel;

use super::{AppController, Special, ViewKind, ViewState, extras};
use crate::drill::RowFilter;
use crate::live::TaskGuard;
use crate::msg::{Intent, UiCmd};
use crate::why_view::{self, SharedWhy, TimelineView, WhyArgs};

fn name_of(obj: &Value) -> &str {
    obj.pointer("/metadata/name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

impl AppController {
    /// `:why`, `:timeline`: `intent` on the row under the top table's cursor,
    /// once the command is done.
    pub(super) fn queue_row(&mut self, intent: Intent, command: &str) {
        let top = self.views.last();
        let row = top
            .filter(|v| matches!(v.kind, ViewKind::Table) && v.special != Special::Mixed)
            .and_then(|v| v.loc.as_ref()?.selected.clone());
        match row {
            Some((Some(ns), name)) => self.queued = Some((format!("{ns}/{name}"), intent)),
            Some((None, name)) => self.queued = Some((name, intent)),
            None => self.err(format!(
                ":{command} needs a selected row of a resource table"
            )),
        }
    }

    /// Push the why view of `obj`, of `gvr`, and gather its evidence.
    pub(super) fn why(&mut self, gvr: &Gvr, obj: Value) {
        let Some(live) = &self.live else {
            return self.err("not connected");
        };
        let kind = live.discovery.get(gvr).map(|i| i.kind.clone());
        let title = format!("why({})", name_of(&obj));
        let view =
            FindingsView::loading(title, "gathering evidence…").with_theme(self.cfg.theme.clone());
        let (again, asked) = unbounded_channel();
        let view = SharedWhy::new(view, again);
        let args = WhyArgs {
            client: live.session.client().clone(),
            gvr: gvr.clone(),
            kind,
            obj,
            view: view.clone(),
            again: asked,
            tx: self.actions.clone(),
        };
        let state = ViewState {
            task: Some(TaskGuard(tokio::spawn(why_view::run(args)))),
            ..extras::blank(ViewKind::Panel, gvr.clone())
        };
        self.push_view(state, UiCmd::PushWhy(view));
    }

    /// Push the timeline of `obj`, of `gvr`.
    pub(super) fn timeline(&mut self, gvr: &Gvr, obj: &Value) {
        let (namespace, name) = k9rs_core::json::identity(obj).unwrap_or_default();
        let key = TimelineKey::new(gvr, namespace.as_deref(), &name);
        let view = FindingsView::loading(format!("timeline({name})"), "")
            .with_theme(self.cfg.theme.clone());
        let view = TimelineView::new(view, self.timeline.clone(), key);
        let state = extras::blank(ViewKind::Panel, gvr.clone());
        self.push_view(state, UiCmd::PushTimeline(Box::new(view)));
    }

    /// Enter on a why line about `key`: its table, narrowed to it.
    pub(super) fn open_object(&mut self, key: &ObjectKey) {
        let filter = RowFilter::Selectors {
            labels: String::new(),
            fields: format!("metadata.name={}", key.name),
        };
        let scope = key
            .namespace
            .clone()
            .map_or(Scope::Cluster, Scope::Namespace);
        self.open_table((*key.gvr).clone(), scope, filter, None, None);
    }
}
