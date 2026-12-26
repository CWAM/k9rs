//! `:explain` and the explain key: open the schema browser for a kind.

use std::sync::Arc;

use k9rs_core::{Action, Gvr};
use k9rs_kube::{OpenApiCache, fetch_openapi};
use k9rs_resources::explain::Schema;
use k9rs_tui::{SchemaView, SharedSchema};

use super::{AppController, Special, ViewKind, extras};
use crate::live::TaskGuard;
use crate::msg::UiCmd;

const USAGE: &str = "usage: :explain <kind>[.field.path]";

impl AppController {
    /// `:explain [<kind>[.field.path]]`; without an argument, the kind of the
    /// view on top.
    pub(super) fn explain_command(&mut self, target: Option<&str>) {
        let Some(target) = target else {
            return self.explain_view(None);
        };
        // `deployments.apps.spec`: the longest front part that names a kind.
        let parts: Vec<&str> = target.split('.').collect();
        let found = (1..=parts.len()).rev().find_map(|n| {
            let gvr = self.resolve(&parts[..n].join("."))?;
            Some((gvr, &parts[n..]))
        });
        match found {
            Some((gvr, path)) => {
                let path = path.iter().filter(|p| !p.is_empty());
                self.open_explain(&gvr, path.map(|p| (*p).to_owned()).collect());
            }
            None => self.err(format!("unknown resource {target:?}; {USAGE}")),
        }
    }

    /// The explain key on a table or YAML view; `row` is the row under the
    /// cursor, which names its kind in mixed views.
    pub(super) fn explain_view(&mut self, row: Option<&str>) {
        let target = self.views.last().and_then(|top| {
            if !matches!(top.kind, ViewKind::Table | ViewKind::Detail) {
                return None;
            }
            if top.containers_of.is_some() {
                let path = vec!["spec".to_owned(), "containers".to_owned()];
                return Some((Gvr::pods(), path));
            }
            if top.special == Special::Mixed {
                let kind = row?.split_once('|')?.0;
                let (gvr, _) = top.mixed.iter().find(|(g, _)| g.to_string() == kind)?;
                return Some((gvr.clone(), Vec::new()));
            }
            if matches!(top.extra, extras::Extra::HelmDetail { .. }) || top.special == Special::Helm
            {
                return None;
            }
            Some((top.gvr.clone(), Vec::new()))
        });
        match target {
            Some((gvr, path)) => self.open_explain(&gvr, path),
            None => self.err("nothing to explain here"),
        }
    }

    /// Push the browser and read the schema behind it.
    fn open_explain(&mut self, gvr: &Gvr, path: Vec<String>) {
        let Some(live) = &self.live else {
            return self.err("not connected");
        };
        let Some(info) = live.discovery.get(gvr) else {
            return self.err("nothing to explain here");
        };
        let kind = info.kind.clone();
        let name = if gvr.group.is_empty() {
            gvr.resource.clone()
        } else {
            format!("{}.{}", gvr.resource, gvr.group)
        };
        let client = live.session.client().clone();
        let cache = self.cfg.cache_dir.clone().map(|dir| OpenApiCache {
            dir,
            cluster: live.context.clone(),
            server_version: live
                .session
                .server_version()
                .map(|v| v.git_version.clone())
                .unwrap_or_default(),
        });
        let view = SchemaView::loading(name, path).with_theme(self.cfg.theme.clone());
        let view = SharedSchema::new(view);
        let task = {
            let (view, gvr, actions) = (view.clone(), gvr.clone(), self.actions.clone());
            tokio::spawn(async move {
                let schema = match fetch_openapi(&client, &gvr, cache.as_ref()).await {
                    Ok(doc) => Schema::for_kind(Arc::new(doc), &gvr.group, &gvr.version, &kind)
                        .ok_or_else(|| format!("the server publishes no schema for {kind}")),
                    Err(e) => Err(format!("cannot read the schema: {e}")),
                };
                let wrong = view.lock().set_schema(schema);
                if let Some(wrong) = wrong {
                    let _ = actions.send(Action::Error(wrong));
                }
                let _ = actions.send(Action::Render);
            })
        };
        let state = super::ViewState {
            task: Some(TaskGuard(task)),
            ..extras::blank(ViewKind::Panel, gvr.clone())
        };
        self.push_view(state, UiCmd::PushSchema(view));
    }
}
