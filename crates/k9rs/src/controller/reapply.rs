//! `ui.reactive`: what a changed `views.yaml`, `keymap.yaml` or preset means
//! for the views already open.

use std::sync::{Arc, Mutex};

use k9rs_core::{Gvr, Scope};
use k9rs_kube::MetricsTarget;
use k9rs_resources::{DataSource, Registry};
use k9rs_tui::SortProbe;

use super::{AppController, ViewState, nav};
use crate::drill::RowFilter;
use crate::keys;
use crate::live::{self, LiveArgs, Store, TaskGuard};
use crate::msg::UiCmd;
use crate::multi::Namespaces;

/// What it takes to start the live task of a table again.
pub(super) struct Opened {
    pub listed: Namespaces,
    pub filter: RowFilter,
    pub sort: SortProbe,
}

/// What the configuration currently says about an open table.
pub(super) struct TableSettings {
    view: Gvr,
    /// The descriptor in full, and whether there is a sparkline.
    columns: String,
    sort: Option<(String, bool)>,
}

impl AppController {
    /// Start the task that feeds the table `view` shows.
    pub(super) fn spawn_table(
        &self,
        view: Gvr,
        data_gvr: Gvr,
        opened: &Opened,
        containers_of: Option<(String, String)>,
        store: Arc<Mutex<Store>>,
    ) -> Option<TaskGuard> {
        let live = self.live.as_ref()?;
        let listed = &opened.listed;
        let scope = listed.covering();
        let desc = if containers_of.is_some() {
            self.descriptor(&Registry::containers_gvr())
        } else {
            self.descriptor(&data_gvr)
        };
        let namespaced = self.namespaced(&data_gvr);
        let mgr = live.session.reflectors();
        // What the rows need decides what is downloaded (#4248): secrets are
        // watched by their metadata only, and fetched whole when opened.
        let source = desc
            .as_ref()
            .map_or(DataSource::ServerTable, |d| d.source());
        let sub = nav::watch(mgr, &data_gvr, listed, source != DataSource::Full);
        let uses_metrics = desc.as_ref().is_some_and(|d| d.uses_metrics());
        let metrics = listed
            .scopes()
            .iter()
            // Nodes are cluster-wide; pods are asked for namespace by namespace,
            // which is all a namespaced user may do.
            .map(|s| match (data_gvr.resource.as_str(), s) {
                ("nodes", _) => MetricsTarget::Nodes,
                (_, Scope::Namespace(n)) => MetricsTarget::Pods(Some(n.clone())),
                _ => MetricsTarget::Pods(None),
            })
            .filter(|_| uses_metrics)
            .map(|target| live.metrics.subscribe(target))
            .collect();
        // The nodes view fills its PODS column from a full pods watch (spec.nodeName
        // is not in metadata); the subscription is dropped with the view.
        let count_pods = !self.cfg.settings.disable_pod_counting;
        let pods = (count_pods && data_gvr.resource == "nodes" && desc.is_some())
            .then(|| mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces));
        let args = LiveArgs {
            view_gvr: view,
            data_gvr,
            scope,
            list: listed.scopes(),
            namespaced,
            desc,
            filter: opened.filter.clone(),
            containers_of,
            sub,
            metrics,
            pods,
            forwards: Some(self.marks.subscribe()),
            store,
            tx: self.actions.clone(),
            client: live.session.client().clone(),
            sort: opened.sort.clone(),
            sparklines: self.cfg.sparklines,
        };
        Some(TaskGuard(tokio::spawn(live::run(args))))
    }

    /// The configured sort of a table of `data_gvr`.
    pub(super) fn configured_sort(&self, data_gvr: &Gvr) -> Option<(String, bool)> {
        self.cfg.sorts.get(data_gvr).map(|s| {
            let newest_first = s.descending(&self.cfg.registry, data_gvr);
            (s.column.clone(), newest_first)
        })
    }

    /// What the open tables are made of now; compare after a reload.
    pub(super) fn table_settings(&self) -> Vec<TableSettings> {
        let settings = |v: &ViewState| {
            v.opened.as_ref()?;
            let containers = v.containers_of.is_some();
            let desc = if containers {
                self.descriptor(&Registry::containers_gvr())
            } else {
                self.descriptor(&v.gvr)
            };
            Some(TableSettings {
                view: v.view_gvr.clone(),
                columns: format!("{desc:?} {}", self.cfg.sparklines),
                sort: (!containers)
                    .then(|| self.configured_sort(&v.gvr))
                    .flatten(),
            })
        };
        self.views.iter().filter_map(settings).collect()
    }

    /// Give the open tables the columns and sort that changed since `before`.
    pub(super) fn reapply_tables(&mut self, before: &[TableSettings]) {
        for now in self.table_settings() {
            let Some(old) = before.iter().find(|b| b.view == now.view) else {
                continue;
            };
            // A sort nobody configured any more stays as it is on screen.
            if old.sort != now.sort
                && let Some((column, newest_first)) = now.sort
            {
                self.ui(UiCmd::Resort {
                    view: now.view.clone(),
                    column,
                    newest_first,
                });
            }
            if old.columns == now.columns {
                continue;
            }
            let Some(at) = self.views.iter().position(|v| v.view_gvr == now.view) else {
                continue;
            };
            let v = &self.views[at];
            // Subscribes before the old task lets go, so the watch stays up.
            let task = v.opened.as_ref().and_then(|opened| {
                self.spawn_table(
                    v.view_gvr.clone(),
                    v.gvr.clone(),
                    opened,
                    v.containers_of.clone(),
                    Arc::clone(&v.store),
                )
            });
            if let Some(task) = task {
                self.views[at].task = Some(task);
            }
        }
    }

    /// Read `keymap.yaml` and the preset again.
    pub(super) fn reload_keys(&mut self, preset: &str) {
        let Some(dir) = self.cfg.config_dir.clone() else {
            return;
        };
        let (keys, problems) = keys::load_configured(preset, Some(&dir));
        self.cfg.key_problems = problems;
        self.svc.set_keys(Arc::clone(&keys));
        self.ui(UiCmd::Keys(keys));
    }

    pub(super) fn new_sort_probe(configured: Option<(String, bool)>) -> SortProbe {
        SortProbe::new(Mutex::new(configured))
    }
}
