//! Controller glue for the helm, xray and diff views (a child module so it can
//! reach the controller's state without widening its API).

use crate::actions::ViewCtx;
use crate::keys::Press;
use crate::multi::{self, Namespaces};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use k9rs_core::{Gvr, Key, KeyCode, ObjectKey, PackedObject, Scope};
use k9rs_helm::Driver;
use k9rs_helm::{HelmAction, ReleaseId, ReleaseMeta, helm_available};
use k9rs_kube::{ClusterSession, ConnectOptions, Discovery, Kubeconfigs};

use k9rs_tui::{DetailFeed, ProgressDialog, ProgressLines, Selection, TreeView};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::gaps::{Limits, Reopen};
use super::{AppController, DISCOVERY_TTL, Special, ViewKind, ViewState, view_gvr};
use crate::command::{DiffCmd, DiffSide, NsArg, ResourceCmd};
use crate::helm_view::{self, Content, Page, SharedHelm};
use crate::history::{HelmPage, Target};
use crate::live::{Store, TaskGuard, packed_key};
use crate::live_diff::{LiveDiff, PairSide, live_pair};
use crate::msg::{Intent, UiCmd};
use crate::xray::{Gate, SharedTree, Xray};

/// What a view holds besides the common [`ViewState`] fields.
#[derive(Default)]
pub(super) enum Extra {
    /// Nothing.
    #[default]
    None,
    /// A releases or history table.
    Helm { page: Page, data: SharedHelm },
    /// Values, manifest, notes or diff of a release.
    HelmDetail {
        release: Arc<k9rs_helm::Release>,
        content: Content,
    },
    /// A YAML view showing the diff against last-applied.
    LastApplied(LiveDiff),
}

/// A view with every field at rest.
pub(super) fn blank(kind: ViewKind, gvr: Gvr) -> ViewState {
    ViewState {
        id: 0,
        kind,
        view_gvr: gvr.clone(),
        scope_ns: None,
        special: Special::None,
        gvr,
        containers_of: None,
        partial: false,
        store: Arc::default(),
        detail: None,
        decoded: false,
        log: None,
        extra: Extra::None,
        task: None,
        opened: None,
        loc: None,
        listed: Vec::new(),
        mixed: Vec::new(),
        limits: None,
    }
}

impl AppController {
    // -------------------------------------------------------------- helm

    /// `:helm [ns] [/filter]`.
    pub(super) fn open_helm(&mut self, r: ResourceCmd) {
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return;
        }
        let scope = r.namespace.map_or_else(|| self.active(), Namespaces::from);
        let filter = r.filter;
        let then = move |c: &mut Self| {
            if let Some(f) = filter {
                c.ui(UiCmd::SetFilter(f));
            }
        };
        self.open_helm_table_then(Page::Releases, scope, SharedHelm::default(), then);
    }

    pub(super) fn open_helm_table(
        &mut self,
        page: Page,
        listed: impl Into<Namespaces>,
        data: SharedHelm,
    ) {
        self.open_helm_table_then(page, listed, data, |_| {});
    }

    /// [`Self::open_helm_table`], then `then`.
    pub(super) fn open_helm_table_then(
        &mut self,
        page: Page,
        listed: impl Into<Namespaces>,
        data: SharedHelm,
        then: impl FnOnce(&mut Self) + Send + 'static,
    ) {
        let listed: Namespaces = listed.into();
        let stores = [Driver::Secret, Driver::ConfigMap].map(helm_view::storage_gvr);
        let reopen = Reopen::Helm {
            page: page.clone(),
            data: data.clone(),
        };
        self.limits_then(stores.to_vec(), listed.clone(), reopen, move |c, limits| {
            c.push_helm_table(page, listed, data, &limits);
            then(c);
        });
    }

    fn push_helm_table(
        &mut self,
        page: Page,
        listed: Namespaces,
        data: SharedHelm,
        limits: &Limits,
    ) {
        let task_actions = self.task_actions();
        let scope = listed.covering();
        let stores = [Driver::Secret, Driver::ConfigMap].map(helm_view::storage_gvr);
        let Some(live) = &self.live else { return };
        let id = self.next_id;
        self.next_id += 1;
        let vg = view_gvr(id, &k9rs_helm::rows::gvr());
        let storage = helm_view::Storage::subscribe_listed(
            live.session.reflectors(),
            stores.each_ref().map(|g| limits.listed(g)),
            "owner=helm",
        );
        let ns = match &scope {
            Scope::Namespace(n) => Some(n.clone()),
            _ => None,
        };
        let title = match (&page, &ns) {
            (Page::Releases, Some(n)) => format!("helm({n})"),
            (Page::Releases, None) if matches!(listed, Namespaces::Many(_)) => {
                format!("helm({})", listed.label())
            }
            (Page::Releases, None) => "helm".to_owned(),
            (Page::History(r), _) => format!("history({})", r.name),
        };

        let hints = helm_view::hints(&page, !self.state.read_only && helm_available());
        let revisions = match &page {
            Page::History(id) => Some(id.clone()),
            Page::Releases => None,
        };
        let args = helm_view::TableArgs {
            view: vg.clone(),
            page: page.clone(),
            storage,
            data: data.clone(),
            client: live.session.client().clone(),
            tx: task_actions,
        };
        let view = ViewState {
            view_gvr: vg.clone(),
            scope_ns: ns,
            special: Special::Helm,
            extra: Extra::Helm { page, data },
            limits: Some(limits.clone()),
            ..blank(ViewKind::Table, helm_view::storage_gvr(Driver::Secret))
        };
        self.push_view(
            view,
            UiCmd::PushTable {
                gvr: vg.clone(),
                title: limits.title(title),
            },
        );
        // After the push, so that no row can arrive before the table.
        let task = tokio::spawn(helm_view::run_table(args));
        self.set_task(TaskGuard(task));
        self.ui(UiCmd::Hints { view: vg, hints });
        self.send_header(k9rs_tui::chrome::Rbac::Unknown);
        self.check_rbac(&helm_view::storage_gvr(Driver::Secret), &listed);
        if let Some(id) = revisions {
            self.record(Target::HelmHistory(id), listed);
        }
    }

    /// The revision a row key of the top helm table stands for.
    fn helm_row(&self, key: &str) -> Option<(Page, SharedHelm, ReleaseMeta)> {
        let Extra::Helm { page, data } = &self.views.last()?.extra else {
            return None;
        };
        let (ns, name) = key.split_once('/')?;
        let found = {
            let d = data.lock();
            match page {
                Page::Releases => d
                    .index
                    .latest_of(&ReleaseId {
                        namespace: ns.to_owned(),
                        name: name.to_owned(),
                    })
                    .cloned(),
                Page::History(id) => name
                    .rsplit_once(':')
                    .and_then(|(_, rev)| d.index.revision(id, rev.parse().ok()?).cloned()),
            }
        };
        Some((page.clone(), data.clone(), found?))
    }

    /// Enter / `y` / `d` on a helm row.
    pub(super) fn helm_select(&mut self, key: &str, intent: Intent) {
        match intent {
            Intent::Drill => {
                let Some((page, data, meta)) = self.helm_row(key) else {
                    return;
                };
                if page == Page::Releases {
                    let scope = Scope::Namespace(meta.id.namespace.clone());
                    self.open_helm_table(Page::History(meta.id), scope, data);
                } else {
                    self.helm_detail(key, HelmPage::Values);
                }
            }
            Intent::Yaml => self.helm_detail(key, HelmPage::Manifest),
            Intent::Describe => self.helm_detail(key, HelmPage::Notes),
            _ => {}
        }
    }

    fn helm_detail(&mut self, key: &str, page: HelmPage) {
        let Some((_, data, meta)) = self.helm_row(key) else {
            return;
        };
        self.show_helm_page(data, meta, page);
    }

    fn helm_diff(&mut self, key: &str) {
        let Some((table, data, meta)) = self.helm_row(key) else {
            return;
        };
        let previous = data
            .lock()
            .index
            .history(&meta.id)
            .into_iter()
            .rev()
            .find(|m| m.revision < meta.revision)
            .cloned();
        let Some(old) = previous else {
            self.act(k9rs_core::Action::Status(
                "no earlier revision to compare with".into(),
            ));
            return;
        };
        let latest = table == Page::Releases;
        self.show_helm_page(data, meta, HelmPage::Diff { old, latest });
    }

    pub(super) fn push_helm_detail(
        &mut self,
        release: Arc<k9rs_helm::Release>,
        content: Content,
        follow: Option<helm_view::DiffSource>,
    ) {
        let task_actions = self.task_actions();
        let (title, text, gutter) = helm_view::render(&release, &content);
        // A diff stays current while it is open.
        let feed = follow.map(|source| {
            let feed = DetailFeed::default();
            let task = tokio::spawn(helm_view::follow_diff(source, feed.clone(), task_actions));
            (feed, TaskGuard(task))
        });
        let (feed, task) = feed.unzip();
        let view = ViewState {
            task,
            extra: Extra::HelmDetail { release, content },
            ..blank(ViewKind::Detail, helm_view::storage_gvr(Driver::Secret))
        };
        let push = match gutter {
            Some(gutter) => UiCmd::PushDiff {
                title,
                text,
                gutter,
                feed,
            },
            None => UiCmd::PushDetail { title, text },
        };
        self.push_view(view, push);
    }

    /// `a` in a values view: all values / user values.
    pub(super) fn toggle_values(&mut self) {
        let Some(Extra::HelmDetail { release, content }) =
            self.views.last_mut().map(|v| &mut v.extra)
        else {
            return;
        };
        let Content::Values { all } = content else {
            return;
        };
        *all = !*all;
        let (_, text, _) = helm_view::render(release, content);
        let view = self.top_id();
        self.ui(UiCmd::SetDetailText { view, text });
    }

    fn helm_mutate(&mut self, key: &str, rollback: bool) {
        let Some((page, _, meta)) = self.helm_row(key) else {
            return;
        };
        // Rollback works on history rows, uninstall on releases.
        if rollback == (page == Page::Releases) {
            return;
        }
        if self.state.read_only {
            self.err("read-only mode: helm changes are disabled");
            return;
        }
        if !helm_available() {
            self.err("helm is not installed (not found on PATH)");
            return;
        }
        let Some(live) = &self.live else { return };
        let sources: Vec<String> = self
            .cfg
            .kubeconfigs
            .sources()
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        let mutation = helm_view::Mutation {
            action: if rollback {
                HelmAction::Rollback { rev: meta.revision }
            } else {
                HelmAction::Uninstall
            },
            driver: meta.driver,
            id: meta.id,
            context: live.context.clone(),
            kubeconfig: sources.join(if cfg!(windows) { ";" } else { ":" }),
        };
        let (io, rt) = self.svc.flow_holding_keys();
        tokio::spawn(async move {
            helm_view::mutate(io.clone(), rt, mutation).await;
            // Release held keys even if the flow ended before any dialog.
            io.idle();
        });
    }

    /// Keys of helm tables and `shift-x`. `true` when consumed.
    pub(super) fn extra_key(&mut self, press: &Press, sel: &Selection) -> bool {
        let key = press.key;
        let Some(top) = self.views.last() else {
            return false;
        };
        if matches!(top.extra, Extra::Helm { .. }) {
            // Anything else (number keys: namespaces) stays with the table.
            let id = match (key.ctrl, key.code) {
                (false, KeyCode::Char('v')) => "helm.values",
                (false, KeyCode::Char('m')) => "helm.manifest",
                (false, KeyCode::Char('n')) => "helm.notes",
                (false, KeyCode::Char('D')) => "helm.diff",
                (false, KeyCode::Char('r')) => "helm.rollback",
                (true, KeyCode::Char('d')) => "delete",
                _ => "",
            };
            let bound = !id.is_empty() && press.allows(id);
            let Some(row) = sel.key.as_ref().map(ToString::to_string) else {
                return bound;
            };
            match key.code {
                _ if !bound => {}
                KeyCode::Char('v') => self.helm_detail(&row, HelmPage::Values),
                KeyCode::Char('m') => self.helm_detail(&row, HelmPage::Manifest),
                KeyCode::Char('n') => self.helm_detail(&row, HelmPage::Notes),
                KeyCode::Char('D') => self.helm_diff(&row),
                KeyCode::Char('r') => self.helm_mutate(&row, true),
                _ => self.helm_mutate(&row, false),
            }
            return bound;
        }
        let plain_table = top.special == Special::None && top.containers_of.is_none();
        if plain_table
            && press.allows("table.xray")
            && !key.ctrl
            && !key.alt
            && key.code == KeyCode::Char('X')
        {
            if let Some(k) = &sel.key {
                let gvr = top.gvr.clone();
                let scope = k.namespace.clone().map_or(Scope::Cluster, Scope::Namespace);
                let only = Some((k.namespace.clone(), k.name.clone()));
                self.push_xray(gvr, scope.into(), only);
            }
            return true;
        }
        if (plain_table || top.special == Special::Mixed)
            && press.allows("table.warnings")
            && !key.ctrl
            && !key.alt
            && key.code == KeyCode::Char('W')
            && matches!(top.kind, ViewKind::Table)
        {
            self.toggle_event_marks(sel);
            return true;
        }
        false
    }

    /// Do tables mark the rows with recent warnings?
    pub(super) fn marks_events(&self) -> bool {
        self.event_marks
            .unwrap_or(self.cfg.settings.ui.event_markers)
    }

    /// `shift-w`: show or hide the `EV` column, by opening the table again with
    /// the same filter and cursor.
    fn toggle_event_marks(&mut self, sel: &Selection) {
        let Some(top) = self.views.last() else { return };
        let Some(loc) = top.loc.clone() else { return };
        let table = match loc.target {
            Target::Table {
                gvr,
                rows,
                containers_of: None,
            } => Ok((gvr, rows)),
            Target::Mixed { title, kinds } => Err((title, kinds)),
            _ => return,
        };
        let on = !self.marks_events();
        self.event_marks = Some(on);
        self.restriction = self.restrictions.get(&top.view_gvr).cloned();
        let selected = sel
            .key
            .as_ref()
            .map(|k| (k.namespace.clone(), k.name.clone()));
        self.restore = Some((sel.filter.clone(), selected));
        match table {
            Ok((gvr, rows)) => {
                self.replace_top();
                self.open_table(gvr, loc.scope, rows, None, None);
            }
            // May wait for access reviews: the old view stays meanwhile.
            Err((title, kinds)) => {
                self.replacing_next = true;
                self.open_mixed_again(title, kinds, loc.scope);
            }
        }
        self.act(k9rs_core::Action::Status(
            if on {
                "warning marks on"
            } else {
                "warning marks off"
            }
            .into(),
        ));
    }

    // -------------------------------------------------------------- xray

    /// `:xray <kind> [ns]`.
    pub(super) fn open_xray(&mut self, kind: &str, ns: Option<NsArg>) {
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return;
        }
        let Some(gvr) = self.resolve(kind) else {
            self.err(format!("unknown resource {kind:?} (try :aliases)"));
            return;
        };
        let Some(ns) = ns else {
            let scope = self.scope_for(&gvr, None);
            return self.push_xray(gvr, scope, None);
        };
        // The tree goes on top of the table reopened there.
        let rerun = self.rerun.take();
        self.use_active(ns.into());
        self.send_header(k9rs_tui::chrome::Rbac::Unknown);
        let status = format!("namespace: {}", self.ns_label());
        self.act(k9rs_core::Action::Status(status));
        self.reopen_top(move |c| {
            c.rerun = rerun;
            let scope = c.scope_for(&gvr, None);
            c.push_xray(gvr, scope, None);
        });
    }

    pub(super) fn push_xray(
        &mut self,
        gvr: Gvr,
        scope: Namespaces,
        only: Option<(Option<String>, String)>,
    ) {
        let Some(live) = &self.live else { return };
        let kinds: Vec<Gvr> = Xray::kinds(&live.discovery, &gvr)
            .into_iter()
            .map(|(g, _)| g)
            .collect();
        let reopen = Reopen::Xray {
            root: gvr.clone(),
            only: only.clone(),
        };
        self.limits_then(kinds, scope, reopen, move |c, limits| {
            c.push_tree(gvr, only, limits);
        });
    }

    fn push_tree(&mut self, gvr: Gvr, only: Option<(Option<String>, String)>, limits: Limits) {
        let task_actions = self.task_actions();
        let Some(live) = &self.live else { return };
        let xray = Xray::subscribe(
            live.session.reflectors(),
            &live.discovery,
            gvr.clone(),
            limits.asked.clone(),
            |g| limits.listed(g).cloned(),
            only,
        );
        let xray = xray.with_gate(Gate {
            access: live.access.clone(),
            registry: self.cfg.registry.clone(),
        });
        let view = TreeView::new(Vec::new())
            .with_read_only(self.svc.read_only_gate())
            .with_theme(self.cfg.theme.clone())
            .with_note(limits.note.clone());
        let tree = SharedTree::new(view);
        let task = tokio::spawn(xray.run(tree.clone(), task_actions));
        let view = ViewState {
            task: Some(TaskGuard(task)),
            limits: Some(limits),
            ..blank(ViewKind::Tree, gvr)
        };
        self.push_view(view, UiCmd::PushTree(tree.clone()));
    }

    /// An action key on a tree node: the same actions as on a table row of
    /// its kind. With nodes marked, the tree acts as a mixed-kind table does.
    pub(super) fn node_key(&mut self, press: Press, selection: Selection) {
        let Some(cursor) = selection.key.clone() else {
            return;
        };
        // A tree node is one object; sanitize is about a whole pod table.
        if press.key == Key::new(KeyCode::Char('z')) && press.allows("sanitize") {
            self.err("sanitize works in pod tables");
            return;
        }
        let Some(client) = self.live.as_ref().map(|l| l.session.client().clone()) else {
            return;
        };
        let mut wanted = vec![cursor.clone()];
        wanted.extend(selection.marked.iter().filter(|k| **k != cursor).cloned());
        let get = {
            let wanted = wanted.clone();
            async move {
                futures::future::join_all(wanted.iter().map(|key| {
                    let ns = key.namespace.as_deref();
                    k9rs_kube::fetch::get_object(&client, &key.gvr, ns, &key.name)
                }))
                .await
            }
        };
        self.fetch(get, move |c, fetched| {
            Box::pin(async move { c.node_action(press, selection, &wanted, fetched) })
        });
    }

    /// The action of `press` on the tree nodes `wanted`, now read.
    fn node_action(
        &mut self,
        press: Press,
        mut selection: Selection,
        wanted: &[ObjectKey],
        fetched: Vec<k9rs_kube::Result<serde_json::Value>>,
    ) {
        let mut kinds: Vec<(Gvr, Store)> = Vec::new();
        for (key, obj) in wanted.iter().zip(fetched) {
            let obj = match obj {
                Ok(obj) => obj,
                Err(e) => return self.err(e.to_string()),
            };
            let known = kinds.iter().position(|(g, _)| *g == *key.gvr);
            let at = known.unwrap_or_else(|| {
                kinds.push(((*key.gvr).clone(), Store::new()));
                kinds.len() - 1
            });
            if let Some(obj) = PackedObject::new(&obj) {
                kinds[at].1.insert(packed_key(&obj), Arc::new(obj));
            }
        }
        let Some(top) = self.views.last() else { return };
        let mut peers: Vec<ViewCtx> = kinds
            .into_iter()
            .filter_map(|(gvr, store)| {
                let descriptor = self.descriptor(&gvr);
                let store = Arc::new(Mutex::new(store));
                self.kind_ctx(top, &gvr, store, descriptor, true)
            })
            .collect();
        if peers.is_empty() {
            return;
        }
        if selection.marked.is_empty() {
            let mut ctx = peers.swap_remove(0);
            // Actions refuse rows of another view than their context's.
            if let Some(key) = &selection.key {
                ctx.view_gvr = (*key.gvr).clone();
            }
            self.svc.on_key(ctx, press, selection);
            return;
        }
        // Rows of a mixed view say their kind in their key.
        let view = Gvr::new("k9rs.xray", "nodes", top.view_gvr.resource.clone());
        let row = |k: &ObjectKey| {
            let gvr = multi::row_gvr(&view, &k.gvr);
            ObjectKey::new(gvr, k.namespace.clone(), k.name.clone())
        };
        selection.key = selection.key.as_ref().map(row);
        selection.marked = selection.marked.iter().map(row).collect();
        for peer in &mut peers {
            peer.view_gvr = view.clone();
        }
        let peers: Arc<[ViewCtx]> = peers.into();
        let Some(mut ctx) = peers.first().cloned() else {
            return;
        };
        ctx.peers = peers;
        self.svc.on_key(ctx, press, selection);
    }

    /// `y`, `d`, `l` and friends on a tree node, as `<gvr>|ns/name`.
    pub(super) async fn node_select(&mut self, key: &str, intent: Intent) {
        let Some((kind, key)) = key.split_once('|') else {
            return;
        };
        let Some(live) = &self.live else { return };
        let Some(gvr) = Xray::kinds(&live.discovery, &Gvr::pods())
            .into_iter()
            .map(|(g, _)| g)
            .chain(live.discovery.iter().map(|(g, _)| g.clone()))
            .find(|g| g.to_string() == kind)
        else {
            return;
        };
        let (namespace, name) = match key.split_once('/') {
            Some((ns, n)) => (Some(ns.to_owned()), n),
            None => (None, key),
        };
        let row = super::RowRef {
            gvr,
            namespace,
            name: name.to_owned(),
            key: key.to_owned(),
            in_containers: false,
        };
        self.show(intent, row, None).await;
    }

    /// Enter on a tree node: its YAML.
    pub(super) async fn open_node(&mut self, key: ObjectKey) {
        let row = super::RowRef {
            gvr: (*key.gvr).clone(),
            namespace: key.namespace.clone(),
            name: key.name.clone(),
            key: key.to_string(),
            in_containers: false,
        };
        self.show(Intent::Yaml, row, None).await;
    }

    // -------------------------------------------------------------- diff

    /// `shift-d` in a YAML view: diff against last-applied, and back.
    pub(super) fn toggle_diff(&mut self) {
        let task_actions = self.task_actions();
        let Some(top) = self.views.last() else { return };
        let decoded = top.decoded;
        let Some(obj) = top.detail.as_ref().map(|d| d.obj.clone()) else {
            return;
        };
        if matches!(top.extra, Extra::LastApplied(_)) {
            self.clear_diff();
            self.refresh_detail();
            return;
        }
        let Some(live) = &self.live else { return };
        let kind = live
            .discovery
            .get(&top.gvr)
            .map(|i| i.kind.clone())
            .unwrap_or_default();
        let client = live.session.client().clone();
        let Some((diff, text, gutter)) =
            LiveDiff::open(client, &top.gvr, kind, obj, decoded, task_actions)
        else {
            self.act(k9rs_core::Action::Status(
                "no last-applied-configuration annotation".into(),
            ));
            return;
        };
        let feed = diff.feed();
        if let Some(top) = self.views.last_mut() {
            top.extra = Extra::LastApplied(diff);
        }
        let view = self.top_id();
        self.ui(UiCmd::SetDiff {
            view,
            text,
            gutter,
            feed,
        });
    }

    /// The YAML view shows plain text again, of the object as the diff last saw
    /// it.
    pub(super) fn clear_diff(&mut self) {
        let Some(top) = self.views.last_mut() else {
            return;
        };
        if let Extra::LastApplied(diff) = &top.extra {
            let obj = diff.object();
            if let Some(detail) = &mut top.detail {
                detail.obj = obj;
            }
            top.extra = Extra::None;
        }
    }

    /// `:diff kind/name a [b]`. Comparing with another context connects and
    /// reads on a background task, behind a progress dialog whose Esc cancels.
    pub(super) fn open_diff(&mut self, cmd: DiffCmd) {
        self.cancel_compare();
        let plan = match self.plan_diff(cmd) {
            Ok(p) => p,
            Err(e) => return self.err(e),
        };
        // As it can be asked again from the history: nothing left to the cursor.
        let explicit = plan.explicit.clone();
        let token = DIFF_TOKENS + self.next_id;
        self.next_id += 1;
        let lines = ProgressLines::default();
        let others = plan.contexts();
        if !others.is_empty() {
            let dialog = ProgressDialog::new(format!("Compare with {others}"), lines.clone());
            self.ui(UiCmd::Dialog {
                token,
                dialog: Box::new(dialog),
            });
        }
        let done = self.compare.done.0.clone();
        let actions = self.actions.clone();
        let task = tokio::spawn(async move {
            let (result, peers) = plan.run(&lines, &actions).await;
            let _ = done.send(Compared {
                token,
                result,
                peers,
            });
        });
        self.compare.running = Some((token, TaskGuard(task), explicit));
    }

    /// Who is compared with what, from what the controller knows now.
    fn plan_diff(&self, cmd: DiffCmd) -> Result<DiffPlan, String> {
        let live = self.live.as_ref().ok_or("not connected")?;
        let gvr = self
            .resolve(&cmd.resource)
            .ok_or_else(|| format!("unknown resource {:?}", cmd.resource))?;
        let namespaced = self.namespaced(&gvr);
        let current = self
            .selected_namespace()
            .unwrap_or_else(|| match &self.namespace {
                Scope::Namespace(n) => n.clone(),
                _ => live.session.default_namespace().to_owned(),
            });
        let here = DiffSide::Namespace(current.clone());
        let (left, right) = match &cmd.right {
            Some(right) => (cmd.left.clone(), right.clone()),
            // One side given: compare what we are looking at with it.
            None => (here, cmd.left.clone()),
        };
        let local = |ns: Option<String>, label: String| Side::Here {
            client: live.session.client().clone(),
            gvr: gvr.clone(),
            ns,
            label,
        };
        let remote_ns = cmd.namespace.clone().unwrap_or(current);
        let explicit = DiffCmd {
            left: left.clone(),
            right: Some(right.clone()),
            namespace: Some(remote_ns.clone()),
            ..cmd.clone()
        };
        let mut sides = Vec::new();
        for side in [left, right] {
            sides.push(match side {
                DiffSide::Namespace(ns) => {
                    if !namespaced {
                        return Err(format!("{} have no namespace", gvr.resource));
                    }
                    local(Some(ns.clone()), ns)
                }
                // The context we are on needs no second connection.
                DiffSide::Context(ctx) if ctx == live.context => {
                    let ns = namespaced.then(|| remote_ns.clone());
                    let label = side_label(&ctx, ns.as_deref());
                    local(ns, label)
                }
                DiffSide::Context(ctx) => Side::Other {
                    known: self.compare.peers.get(&ctx).cloned(),
                    connect: Box::new(self.connect_options(Some(&ctx))),
                    context: ctx,
                    ns: remote_ns.clone(),
                },
            });
        }
        let kind = live.discovery.get(&gvr).map(|i| i.kind.clone());
        Ok(DiffPlan {
            kind: kind.unwrap_or_default(),
            explicit,
            resource: cmd.resource,
            name: cmd.name,
            gvr,
            sides,
            kubeconfigs: self.cfg.kubeconfigs.clone(),
            cache_dir: self.cfg.cache_dir.clone(),
        })
    }

    /// The namespace of the row under the cursor, in a table that lists
    /// several (or all) namespaces.
    fn selected_namespace(&self) -> Option<String> {
        let top = self.views.last()?;
        if !matches!(top.kind, ViewKind::Table) || top.scope_ns.is_some() {
            return None;
        }
        top.loc.as_ref()?.selected.as_ref()?.0.clone()
    }

    /// A background comparison has finished.
    pub(super) fn compared(&mut self, done: Compared) {
        let task_actions = self.task_actions();
        self.compare.peers.extend(done.peers);
        let Some((_, _, cmd)) = self.compare.running.take_if(|(t, ..)| *t == done.token) else {
            return;
        };
        self.ui(UiCmd::CloseDialog(done.token));
        match done.result {
            Ok(d) => {
                let (text, gutter, feed, follow) = live_pair(d.sides, &d.kind, task_actions);
                // The sessions of other contexts live as long as the watches.
                let sessions: Vec<Peer> = self.compare.peers.values().cloned().collect();
                let task = tokio::spawn(async move {
                    follow.await;
                    drop(sessions);
                });
                let view = ViewState {
                    task: Some(TaskGuard(task)),
                    ..blank(ViewKind::Detail, d.gvr)
                };
                self.push_view(
                    view,
                    UiCmd::PushDiff {
                        title: d.title,
                        text,
                        gutter,
                        feed: Some(feed),
                    },
                );
                let scope = self.active();
                self.record(Target::Diff(cmd), scope);
            }
            Err(e) => self.err(e),
        }
    }

    /// Stop a comparison in progress (Esc, or the session it was for is gone).
    pub(super) fn cancel_compare(&mut self) {
        if let Some((token, ..)) = self.compare.running.take() {
            self.ui(UiCmd::CloseDialog(token));
        }
    }

    /// Kubeconfigs changed: sessions made for comparing may be out of date.
    pub(super) fn forget_peers(&mut self) {
        self.compare.peers.clear();
    }
}

/// Dialog tokens of `:diff` start here (below the pipe prompt's).
const DIFF_TOKENS: u64 = 1 << 61;

/// A connection to another context, kept to compare with it again.
#[derive(Clone)]
pub(super) struct Peer {
    session: ClusterSession,
    discovery: Arc<Discovery>,
}

/// The `:diff` in progress and the sessions of earlier ones.
pub(super) struct CompareState {
    running: Option<(u64, TaskGuard, DiffCmd)>,
    peers: HashMap<String, Peer>,
    pub(super) done: (UnboundedSender<Compared>, UnboundedReceiver<Compared>),
}

impl Default for CompareState {
    fn default() -> Self {
        Self {
            running: None,
            peers: HashMap::new(),
            done: unbounded_channel(),
        }
    }
}

impl CompareState {
    pub(super) fn owns(&self, token: u64) -> bool {
        self.running.as_ref().is_some_and(|(t, ..)| *t == token)
    }
}

/// The outcome of one comparison.
pub(super) struct Compared {
    token: u64,
    result: Result<Comparison, String>,
    /// Connections it made.
    peers: Vec<(String, Peer)>,
}

/// Both objects as read, to be compared and followed.
struct Comparison {
    gvr: Gvr,
    title: String,
    /// The kind, as discovery names it.
    kind: String,
    sides: [PairSide; 2],
}

/// One of the two objects.
enum Side {
    /// On the connected cluster.
    Here {
        client: kube::Client,
        gvr: Gvr,
        ns: Option<String>,
        label: String,
    },
    /// In another context.
    Other {
        context: String,
        /// Used if the kind turns out to be namespaced there.
        ns: String,
        known: Option<Peer>,
        /// With that context's proxy; an error only matters if we connect.
        connect: Box<Result<ConnectOptions, String>>,
    },
}

struct DiffPlan {
    kind: String,
    explicit: DiffCmd,
    resource: String,
    name: String,
    gvr: Gvr,
    sides: Vec<Side>,
    kubeconfigs: Arc<Kubeconfigs>,
    cache_dir: Option<PathBuf>,
}

fn side_label(context: &str, ns: Option<&str>) -> String {
    match ns {
        Some(ns) => format!("@{context} {ns}"),
        None => format!("@{context}"),
    }
}

/// `gvr`'s resource as another cluster serves it (its preferred version may
/// differ), and whether it is namespaced there.
fn served(discovery: &Discovery, gvr: &Gvr) -> Option<(Gvr, bool)> {
    let same = |g: &Gvr| g.group == gvr.group && g.resource == gvr.resource;
    let name = if gvr.group.is_empty() {
        gvr.resource.clone()
    } else {
        format!("{}.{}", gvr.resource, gvr.group)
    };
    let found = discovery
        .resolve(&name)
        .filter(same)
        .or_else(|| discovery.iter().map(|(g, _)| g).find(|g| same(g)).cloned())?;
    let namespaced = discovery.get(&found)?.namespaced;
    Some((found, namespaced))
}

impl DiffPlan {
    /// `@a, @b`: the contexts that need their own connection.
    fn contexts(&self) -> String {
        let names: Vec<String> = self
            .sides
            .iter()
            .filter_map(|s| match s {
                Side::Other { context, .. } => Some(format!("@{context}")),
                Side::Here { .. } => None,
            })
            .collect();
        names.join(", ")
    }

    async fn peer(&self, context: &str, connect: &ConnectOptions) -> Result<Peer, String> {
        let session = ClusterSession::connect_with(&self.kubeconfigs, Some(context), connect)
            .await
            .map_err(|e| format!("@{context}: {e}"))?;
        let client = session.client();
        let discovery = match &self.cache_dir {
            Some(dir) => Discovery::load_or_fetch(client, dir, context, DISCOVERY_TTL).await,
            None => Discovery::fetch(client).await,
        }
        .map_err(|e| format!("@{context}: {e}"))?;
        Ok(Peer {
            session,
            discovery: Arc::new(discovery),
        })
    }

    async fn run(
        self,
        progress: &ProgressLines,
        redraw: &UnboundedSender<k9rs_core::Action>,
    ) -> (Result<Comparison, String>, Vec<(String, Peer)>) {
        let mut made: Vec<(String, Peer)> = Vec::new();
        let result = self.compare(progress, redraw, &mut made).await;
        (result, made)
    }

    async fn compare(
        &self,
        progress: &ProgressLines,
        redraw: &UnboundedSender<k9rs_core::Action>,
        made: &mut Vec<(String, Peer)>,
    ) -> Result<Comparison, String> {
        let say = |line: String| {
            progress.set(vec![line]);
            let _ = redraw.send(k9rs_core::Action::Render);
        };
        let mut objects: Vec<PairSide> = Vec::new();
        for side in &self.sides {
            let (client, gvr, ns, label) = match side {
                Side::Here {
                    client,
                    gvr,
                    ns,
                    label,
                } => (client.clone(), gvr.clone(), ns.clone(), label.clone()),
                Side::Other {
                    context,
                    ns,
                    known,
                    connect,
                } => {
                    let cached = made
                        .iter()
                        .find(|(c, _)| c == context)
                        .map(|(_, p)| p.clone())
                        .or_else(|| known.clone());
                    let peer = if let Some(p) = cached {
                        p
                    } else {
                        say(format!("connecting to @{context}…"));
                        let connect = connect
                            .as_ref()
                            .as_ref()
                            .map_err(|e| format!("@{context}: {e}"))?;
                        let p = self.peer(context, connect).await?;
                        made.push((context.clone(), p.clone()));
                        p
                    };
                    let (gvr, namespaced) =
                        served(&peer.discovery, &self.gvr).ok_or_else(|| {
                            format!("@{context} does not serve {}", self.gvr.resource)
                        })?;
                    let ns = namespaced.then(|| ns.clone());
                    let label = side_label(context, ns.as_deref());
                    (peer.session.client().clone(), gvr, ns, label)
                }
            };
            say(format!("reading {label}…"));
            let obj = k9rs_kube::fetch::get_object(&client, &gvr, ns.as_deref(), &self.name)
                .await
                .map_err(|e| format!("{label}: {e}"))?;
            objects.push(PairSide {
                client,
                gvr,
                namespace: ns,
                label,
                obj,
            });
        }
        let sides: [PairSide; 2] = objects
            .try_into()
            .map_err(|_| "nothing to compare".to_owned())?;
        let [a, b] = &sides;
        Ok(Comparison {
            gvr: self.gvr.clone(),
            title: format!(
                "diff {}/{} {} → {}",
                self.resource, self.name, a.label, b.label
            ),
            kind: self.kind.clone(),
            sides,
        })
    }
}
