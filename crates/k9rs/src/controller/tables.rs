//! Resource tables: opening one and what the action layer is told about it.

use std::sync::{Arc, Mutex};

use k9rs_core::{Action, Gvr, Scope};
use k9rs_resources::{DataSource, Descriptor, Registry};
use k9rs_tui::chrome::Rbac;

use super::{AppController, Special, ViewKind, ViewState, extras, reapply, view_gvr};
use crate::actions::ViewCtx;
use crate::drill::RowFilter;
use crate::history::Target;
use crate::live::Store;
use crate::msg::UiCmd;
use crate::multi::Namespaces;
use crate::shell::ExecEnv;

fn kind_label(g: &Gvr) -> String {
    g.resource.clone()
}

impl AppController {
    pub(super) fn open_table(
        &mut self,
        gvr: Gvr,
        scope: impl Into<Namespaces>,
        filter: RowFilter,
        containers_of: Option<(String, String)>,
        text_filter: Option<String>,
    ) {
        let listed: Namespaces = scope.into();
        let scope = listed.covering();
        let kind = if containers_of.is_some() {
            "containers"
        } else {
            gvr.resource.as_str()
        };
        if self.live.is_none() {
            // Nothing will be pushed: the saved filter and cursor go with it.
            self.restore = None;
            return;
        }
        self.prepare_table(kind, text_filter.is_some());
        let target = Target::Table {
            gvr: gvr.clone(),
            rows: filter.clone(),
            containers_of: containers_of.clone(),
        };
        let (desc, data_gvr) = if containers_of.is_some() {
            (self.descriptor(&Registry::containers_gvr()), Gvr::pods())
        } else {
            (self.descriptor(&gvr), gvr.clone())
        };
        let id = self.next_id;
        self.next_id += 1;
        let vg = view_gvr(id, &gvr);
        let namespaced = self.namespaced(&data_gvr);
        let store = Arc::new(Mutex::new(Store::new()));
        let partial = desc.as_ref().is_none_or(|d| d.source() != DataSource::Full);
        let title = match (&containers_of, &scope) {
            (Some((_, pod)), _) => format!("containers({pod})"),
            _ if matches!(listed, Namespaces::Many(_)) => {
                format!("{}({})", kind_label(&gvr), listed.label())
            }
            (None, Scope::Namespace(n)) if namespaced => format!("{}({n})", kind_label(&gvr)),
            _ => kind_label(&gvr),
        };
        let title = match title.strip_prefix(&gvr.resource) {
            Some(rest) if self.cfg.settings.ui.use_full_gvr_title => format!("{gvr}{rest}"),
            _ => title,
        };
        let title = match &filter {
            RowFilter::Selectors { fields, .. } if !fields.is_empty() => {
                format!("{title} {fields}")
            }
            _ => title,
        };
        let restriction = self.restriction.take();
        let limited = restriction.as_ref().is_some_and(|r| r.limited);
        if let Some(r) = restriction {
            self.restrictions.insert(vg.clone(), r);
        }
        let title = if limited {
            format!("{title} {}", crate::degraded::TITLE_MARK)
        } else {
            title
        };
        self.filters.insert(vg.clone(), filter.clone());
        let marked =
            self.marks_events() && containers_of.is_none() && data_gvr.resource != "events";
        // The configured sort, until the view reports the user's.
        let configured = containers_of
            .is_none()
            .then(|| self.configured_sort(&data_gvr))
            .flatten();
        let sort = Self::new_sort_probe(configured.clone());
        let opened = reapply::Opened {
            listed: listed.clone(),
            filter,
            sort: sort.clone(),
            marked,
        };
        let view = ViewState {
            scope_ns: match &scope {
                Scope::Namespace(n) => Some(n.clone()),
                _ => None,
            },
            gvr: data_gvr.clone(),
            containers_of: containers_of.clone(),
            partial,
            store: Arc::clone(&store),
            opened: Some(opened),
            ..extras::blank(ViewKind::Table, vg.clone())
        };
        if let Some((column, newest_first)) = configured {
            self.ui(UiCmd::PrepareSort {
                column,
                newest_first,
            });
        }
        self.ui(UiCmd::SortProbe(sort));
        self.push_view(
            view,
            UiCmd::PushTable {
                gvr: vg.clone(),
                title,
            },
        );
        // After the push, so that nothing it sends can arrive before the table.
        self.start_table(data_gvr.clone(), containers_of, store);
        if let Some(f) = text_filter {
            self.act(Action::SetFilter(f));
        }
        self.send_header(Rbac::Unknown);
        self.check_rbac(&data_gvr, &listed);
        if let Some(ctx) = self.view_ctx() {
            let keys = self.svc.override_keys(&ctx);
            if !keys.is_empty() {
                self.ui(UiCmd::Overrides { view: vg, keys });
            }
            self.svc.refresh_hints(ctx);
        }
        self.record(target, listed);
    }

    /// What the action layer needs to know about the top table. A mixed view
    /// gets the context of its first kind, with all of them as
    /// [`ViewCtx::peers`].
    pub(super) fn view_ctx(&self) -> Option<ViewCtx> {
        let top = self.views.last()?;
        if !matches!(top.kind, ViewKind::Table) {
            return None;
        }
        if top.special == Special::Mixed {
            let peers: Vec<ViewCtx> = top
                .mixed
                .iter()
                .filter_map(|(gvr, store)| {
                    self.kind_ctx(top, gvr, store.clone(), self.descriptor(gvr), true)
                })
                .collect();
            let first = peers.first()?.clone();
            return Some(ViewCtx {
                peers: peers.into(),
                ..first
            });
        }
        let plain = top.special == Special::None && top.containers_of.is_none();
        let descriptor = if plain {
            self.descriptor(&top.gvr)
        } else if top.containers_of.is_some() {
            self.descriptor(&Registry::containers_gvr())
        } else {
            None
        };
        self.kind_ctx(top, &top.gvr, top.store.clone(), descriptor, plain)
    }

    /// The context for rows of `gvr` shown in `top`.
    pub(super) fn kind_ctx(
        &self,
        top: &ViewState,
        gvr: &Gvr,
        store: Arc<Mutex<Store>>,
        descriptor: Option<Arc<Descriptor>>,
        plain: bool,
    ) -> Option<ViewCtx> {
        let live = self.live.as_ref()?;
        let info = live.discovery.get(gvr);
        let mut short_names = info.map(|i| i.short_names.clone()).unwrap_or_default();
        for (alias, target) in &self.cfg.aliases {
            if self.resolve(target).as_ref() == Some(gvr) {
                short_names.push(alias.clone());
            }
        }
        let user = self
            .cfg
            .kubeconfigs
            .context(&live.context)
            .and_then(|c| c.user);
        let sources = self.cfg.kubeconfigs.sources();
        let kubeconfig = (!sources.is_empty()).then(|| {
            sources
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(":")
        });
        Some(ViewCtx {
            view_gvr: top.view_gvr.clone(),
            gvr: gvr.clone(),
            descriptor,
            scope_ns: top.scope_ns.clone(),
            store,
            client: live.session.client().clone(),
            discovery: live.discovery.clone(),
            access: live.access.clone(),
            read_only: self.state.read_only,
            singular: info.map(|i| i.singular.clone()).unwrap_or_default(),
            short_names,
            cluster: k9rs_plugin::ClusterInfo {
                context: Some(live.context.clone()),
                cluster: Some(live.cluster.clone()),
                user,
                groups: None,
                kubeconfig,
            },
            plain,
            pod: top.containers_of.clone(),
            exec: ExecEnv {
                settings: self.cfg.exec.clone(),
                config_dir: self.cfg.config_dir.clone(),
                forwards: Some(live.forwards.forwards()),
            },
            peers: Arc::from([]),
        })
    }

    /// Start the live task of the table just pushed.
    fn start_table(
        &mut self,
        data_gvr: Gvr,
        containers_of: Option<(String, String)>,
        store: Arc<Mutex<Store>>,
    ) {
        let Some(top) = self.views.last() else { return };
        let Some(opened) = &top.opened else { return };
        let task = self.spawn_table(top.view_gvr.clone(), data_gvr, opened, containers_of, store);
        if let Some(task) = task {
            self.set_task(task);
        }
    }
}
