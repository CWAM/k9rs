//! Controller glue for the helm, xray and diff views (a child module so it can
//! reach the controller's state without widening its API).

use crate::multi::Namespaces;
use std::sync::Arc;

use k9rs_core::{Gvr, Key, KeyCode, ObjectKey, Scope};
use k9rs_helm::Driver;
use k9rs_helm::{HelmAction, ReleaseId, ReleaseMeta, helm_available};
use k9rs_kube::ClusterSession;
use k9rs_tui::{DetailFeed, Selection, TreeView};
use serde_json::Value;

use super::{AppController, Special, ViewKind, ViewState, view_gvr};
use crate::command::{DiffCmd, DiffSide, NsArg, ResourceCmd};
use crate::diff_view;
use crate::helm_view::{self, Content, Page, SharedHelm};
use crate::live::TaskGuard;
use crate::live_diff::LiveDiff;
use crate::msg::{Intent, UiCmd};
use crate::xray::{SharedTree, Xray};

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
        kind,
        view_gvr: gvr.clone(),
        scope_ns: None,
        special: Special::None,
        gvr,
        containers_of: None,
        table_fallback: false,
        store: Arc::default(),
        detail: None,
        decoded: false,
        log: None,
        extra: Extra::None,
        task: None,
        loc: None,
        mixed: Vec::new(),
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
        self.open_helm_table(Page::Releases, scope, SharedHelm::default());
        if let Some(f) = r.filter {
            self.act(k9rs_core::Action::SetFilter(f));
        }
    }

    pub(super) fn open_helm_table(
        &mut self,
        page: Page,
        listed: impl Into<Namespaces>,
        data: SharedHelm,
    ) {
        let listed: Namespaces = listed.into();
        let scope = listed.covering();
        let Some(live) = &self.live else { return };
        let id = self.next_id;
        self.next_id += 1;
        let vg = view_gvr(id, &k9rs_helm::rows::gvr());
        let storage =
            helm_view::Storage::subscribe(live.session.reflectors(), &listed, "owner=helm");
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
        let task = tokio::spawn(helm_view::run_table(helm_view::TableArgs {
            view: vg.clone(),
            page: page.clone(),
            storage,
            data: data.clone(),
            client: live.session.client().clone(),
            tx: self.actions.clone(),
        }));
        let hints = helm_view::hints(&page, !self.state.read_only && helm_available());
        self.views.push(ViewState {
            view_gvr: vg.clone(),
            scope_ns: ns,
            special: Special::Helm,
            extra: Extra::Helm { page, data },
            task: Some(TaskGuard(task)),
            ..blank(ViewKind::Table, helm_view::storage_gvr(Driver::Secret))
        });
        self.ui(UiCmd::PushTable {
            gvr: vg.clone(),
            title,
        });
        self.ui(UiCmd::Hints { view: vg, hints });
        self.send_header(k9rs_tui::chrome::Rbac::Unknown);
        self.check_rbac(&helm_view::storage_gvr(Driver::Secret), &listed);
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
    pub(super) async fn helm_select(&mut self, key: &str, intent: Intent) {
        match intent {
            Intent::Drill => {
                let Some((page, data, meta)) = self.helm_row(key) else {
                    return;
                };
                if page == Page::Releases {
                    let scope = Scope::Namespace(meta.id.namespace.clone());
                    self.open_helm_table(Page::History(meta.id), scope, data);
                } else {
                    self.helm_detail(key, Content::Values { all: false }).await;
                }
            }
            Intent::Yaml => self.helm_detail(key, Content::Manifest).await,
            Intent::Describe => self.helm_detail(key, Content::Notes).await,
            _ => {}
        }
    }

    async fn helm_detail(&mut self, key: &str, content: Content) {
        let Some((page, data, meta)) = self.helm_row(key) else {
            return;
        };
        let Some(live) = &self.live else { return };
        let mgr = live.session.reflectors().clone();
        let client = live.session.client().clone();
        match helm_view::load(&client, &data, &meta).await {
            Ok(release) => {
                let follow = matches!(content, Content::Diff(_)).then(|| helm_view::DiffSource {
                    mgr,
                    client,
                    data,
                    id: meta.id.clone(),
                    // From the releases table the diff follows upgrades; a
                    // history row stays on its revision.
                    revision: matches!(page, Page::History(_)).then_some(meta.revision),
                });
                self.push_helm_detail(release, content, follow);
            }
            Err(e) => self.err(e),
        }
    }

    async fn helm_diff(&mut self, key: &str) {
        let Some((_, data, meta)) = self.helm_row(key) else {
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
        let Some(previous) = previous else {
            self.act(k9rs_core::Action::Status(
                "no earlier revision to compare with".into(),
            ));
            return;
        };
        let Some(client) = self.live.as_ref().map(|l| l.session.client().clone()) else {
            return;
        };
        match helm_view::load(&client, &data, &previous).await {
            Ok(old) => self.helm_detail(key, Content::Diff(old)).await,
            Err(e) => self.err(e),
        }
    }

    fn push_helm_detail(
        &mut self,
        release: Arc<k9rs_helm::Release>,
        content: Content,
        follow: Option<helm_view::DiffSource>,
    ) {
        let (title, text, gutter) = helm_view::render(&release, &content);
        // A diff stays current while it is open.
        let feed = follow.map(|source| {
            let feed = DetailFeed::default();
            let task = tokio::spawn(helm_view::follow_diff(
                source,
                feed.clone(),
                self.actions.clone(),
            ));
            (feed, TaskGuard(task))
        });
        let (feed, task) = feed.unzip();
        self.views.push(ViewState {
            task,
            extra: Extra::HelmDetail { release, content },
            ..blank(ViewKind::Detail, helm_view::storage_gvr(Driver::Secret))
        });
        match gutter {
            Some(gutter) => self.ui(UiCmd::PushDiff {
                title,
                text,
                gutter,
                feed,
            }),
            None => self.ui(UiCmd::PushDetail { title, text }),
        }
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
        self.ui(UiCmd::SetDetailText(text));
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
    pub(super) async fn extra_key(&mut self, key: Key, sel: &Selection) -> bool {
        let Some(top) = self.views.last() else {
            return false;
        };
        if matches!(top.extra, Extra::Helm { .. }) {
            // Anything else (number keys: namespaces) stays with the table.
            let bound = matches!(
                (key.ctrl, key.code),
                (false, KeyCode::Char('v' | 'm' | 'n' | 'D' | 'r')) | (true, KeyCode::Char('d'))
            );
            let Some(row) = sel.key.as_ref().map(ToString::to_string) else {
                return bound;
            };
            match key.code {
                _ if !bound => {}
                KeyCode::Char('v') => {
                    self.helm_detail(&row, Content::Values { all: false }).await;
                }
                KeyCode::Char('m') => self.helm_detail(&row, Content::Manifest).await,
                KeyCode::Char('n') => self.helm_detail(&row, Content::Notes).await,
                KeyCode::Char('D') => self.helm_diff(&row).await,
                KeyCode::Char('r') => self.helm_mutate(&row, true),
                _ => self.helm_mutate(&row, false),
            }
            return bound;
        }
        let plain_table = top.special == Special::None && top.containers_of.is_none();
        if plain_table && !key.ctrl && !key.alt && key.code == KeyCode::Char('X') {
            if let Some(k) = &sel.key {
                let gvr = top.gvr.clone();
                let scope = k.namespace.clone().map_or(Scope::Cluster, Scope::Namespace);
                self.push_xray(
                    gvr,
                    scope.into(),
                    Some((k.namespace.clone(), k.name.clone())),
                );
            }
            return true;
        }
        false
    }

    // -------------------------------------------------------------- xray

    /// `:xray <kind> [ns]`.
    pub(super) async fn open_xray(&mut self, kind: &str, ns: Option<NsArg>) {
        if self.live.is_none() {
            self.err("not connected; use :ctx to pick a context");
            return;
        }
        let Some(gvr) = self.resolve(kind) else {
            self.err(format!("unknown resource {kind:?} (try :aliases)"));
            return;
        };
        if let Some(ns) = ns {
            self.set_namespace(ns).await;
        }
        let scope = self.scope_for(&gvr, None);
        self.push_xray(gvr, scope, None);
    }

    fn push_xray(&mut self, gvr: Gvr, scope: Namespaces, only: Option<(Option<String>, String)>) {
        let Some(live) = &self.live else { return };
        let xray = Xray::subscribe(
            live.session.reflectors(),
            &live.discovery,
            gvr.clone(),
            &scope,
            only,
        );
        let tree = SharedTree::new(TreeView::new(Vec::new()).with_theme(self.cfg.theme.clone()));
        let task = tokio::spawn(xray.run(tree.clone(), self.actions.clone()));
        self.views.push(ViewState {
            task: Some(TaskGuard(task)),
            ..blank(ViewKind::Tree, gvr)
        });
        self.ui(UiCmd::PushTree(tree));
    }

    /// Enter on a tree node: its YAML.
    pub(super) async fn open_node(&mut self, key: ObjectKey) {
        let Some(client) = self.live.as_ref().map(|l| l.session.client().clone()) else {
            return;
        };
        let ns = key.namespace.as_deref();
        match k9rs_kube::fetch::get_object(&client, &key.gvr, ns, &key.name).await {
            Ok(obj) => {
                let title = format!("yaml {key}");
                self.push_detail(title, key.gvr, &obj, Intent::Yaml, false, Vec::new());
            }
            Err(e) => self.err(e.to_string()),
        }
    }

    // -------------------------------------------------------------- diff

    /// `shift-d` in a YAML view: diff against last-applied, and back.
    pub(super) fn toggle_diff(&mut self) {
        let Some(top) = self.views.last() else { return };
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
            LiveDiff::open(client, &top.gvr, kind, obj, self.actions.clone())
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
        self.ui(UiCmd::SetDiff { text, gutter, feed });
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

    /// `:diff kind/name a [b]`.
    pub(super) async fn open_diff(&mut self, cmd: DiffCmd) {
        match self.compare(&cmd).await {
            Ok((title, text, gutter)) => {
                let gvr = self.resolve(&cmd.resource).unwrap_or_else(Gvr::pods);
                self.views.push(blank(ViewKind::Detail, gvr));
                self.ui(UiCmd::PushDiff {
                    title,
                    text,
                    gutter,
                    feed: None,
                });
            }
            Err(e) => self.err(e),
        }
    }

    async fn compare(&self, cmd: &DiffCmd) -> Result<(String, String, diff_view::Gutter), String> {
        let live = self.live.as_ref().ok_or("not connected")?;
        let gvr = self
            .resolve(&cmd.resource)
            .ok_or_else(|| format!("unknown resource {:?}", cmd.resource))?;
        let namespaced = self.namespaced(&gvr);
        let current = match &self.namespace {
            Scope::Namespace(n) => n.clone(),
            _ => live.session.default_namespace().to_owned(),
        };
        let here = DiffSide::Namespace(current.clone());
        let (left, right) = match &cmd.right {
            Some(right) => (&cmd.left, right),
            // One side given: compare what we are looking at with it.
            None => (&here, &cmd.left),
        };
        let mut sides: Vec<(String, Value)> = Vec::new();
        for side in [left, right] {
            let (client, ns, label) = match side {
                DiffSide::Namespace(ns) => {
                    if !namespaced {
                        return Err(format!("{} have no namespace", gvr.resource));
                    }
                    (live.session.client().clone(), Some(ns.clone()), ns.clone())
                }
                DiffSide::Context(ctx) => {
                    // TODO(phase-3): reuse sessions and resolve the kind on the
                    // other cluster (its preferred version may differ).
                    let other = ClusterSession::connect_with(
                        &self.cfg.kubeconfigs,
                        Some(ctx),
                        &self.cfg.connect,
                    )
                    .await
                    .map_err(|e| format!("@{ctx}: {e}"))?;
                    let ns = namespaced
                        .then(|| cmd.namespace.clone().unwrap_or_else(|| current.clone()));
                    let label = match &ns {
                        Some(ns) => format!("@{ctx} {ns}"),
                        None => format!("@{ctx}"),
                    };
                    (other.client().clone(), ns, label)
                }
            };
            let obj = k9rs_kube::fetch::get_object(&client, &gvr, ns.as_deref(), &cmd.name)
                .await
                .map_err(|e| format!("{label}: {e}"))?;
            sides.push((label, obj));
        }
        let [(a_label, a), (b_label, b)] = sides.as_slice() else {
            return Err("nothing to compare".to_owned());
        };
        let d = k9rs_resources::diff::diff_objects_across(a_label, a, b_label, b);
        let (text, gutter) = diff_view::across(&d);
        let title = format!("diff {}/{} {a_label} → {b_label}", cmd.resource, cmd.name);
        Ok((title, text, gutter))
    }
}
