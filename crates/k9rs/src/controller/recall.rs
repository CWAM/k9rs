//! History of the views that show one thing (YAML, describe, logs, Helm
//! pages, `:diff`): recording them and opening them again.

use k9rs_core::{Gvr, Related, Scope};
use k9rs_helm::ReleaseMeta;
use k9rs_kube::fetch;
use serde_json::Value;

use super::AppController;
use crate::helm_view::{self, Content, DiffSource, SharedHelm};
use crate::history::{HelmPage, ObjectView, Target};
use crate::msg::Intent;

fn scope_of(namespace: Option<&str>) -> Scope {
    namespace.map_or(Scope::Cluster, |n| Scope::Namespace(n.to_owned()))
}

impl AppController {
    /// Remember the view of `obj` just pushed.
    pub(super) fn record_object(&mut self, gvr: &Gvr, obj: &Value, view: ObjectView) {
        let text = |p| obj.pointer(p).and_then(Value::as_str).map(str::to_owned);
        let Some(name) = text("/metadata/name") else {
            return;
        };
        let namespace = text("/metadata/namespace");
        let scope = scope_of(namespace.as_deref()).into();
        let target = Target::Object {
            gvr: gvr.clone(),
            namespace,
            name,
            view,
        };
        self.record(target, scope);
    }

    /// Read the object again and show it as it was shown.
    pub(super) async fn reopen_object(
        &mut self,
        gvr: Gvr,
        namespace: Option<String>,
        name: String,
        view: ObjectView,
    ) {
        let Some(client) = self.live.as_ref().map(|l| l.session.client().clone()) else {
            return;
        };
        let obj = match fetch::get_object(&client, &gvr, namespace.as_deref(), &name).await {
            Ok(obj) => obj,
            Err(e) => return self.err(e.to_string()),
        };
        let key = namespace
            .as_ref()
            .map_or_else(|| name.clone(), |ns| format!("{ns}/{name}"));
        match view.clone() {
            ObjectView::Yaml { decoded } => {
                let title = if decoded { "decoded" } else { "yaml" };
                self.push_detail(
                    format!("{title} {key}"),
                    gvr.clone(),
                    &obj,
                    Intent::Yaml,
                    decoded,
                    Related::default(),
                );
                self.record_object(&gvr, &obj, view);
            }
            ObjectView::Describe => {
                let related = self.related_for(&gvr, &obj).await;
                self.push_detail(
                    format!("describe {key}"),
                    gvr.clone(),
                    &obj,
                    Intent::Describe,
                    false,
                    related,
                );
                self.record_object(&gvr, &obj, view);
            }
            ObjectView::Logs {
                container,
                previous,
            } => self.open_logs(&gvr, &obj, container, previous).await,
        }
    }

    /// Show one page of a release revision, and remember it.
    pub(super) async fn show_helm_page(
        &mut self,
        data: SharedHelm,
        meta: ReleaseMeta,
        page: HelmPage,
    ) {
        let Some(live) = &self.live else { return };
        let client = live.session.client().clone();
        let mgr = live.session.reflectors().clone();
        let release = match helm_view::load(&client, &data, &meta).await {
            Ok(r) => r,
            Err(e) => return self.err(e),
        };
        let (content, follow) = match &page {
            HelmPage::Values => (Content::Values { all: false }, None),
            HelmPage::Manifest => (Content::Manifest, None),
            HelmPage::Notes => (Content::Notes, None),
            HelmPage::Diff { old, latest } => {
                let old = match helm_view::load(&client, &data, old).await {
                    Ok(r) => r,
                    Err(e) => return self.err(e),
                };
                let follow = DiffSource {
                    mgr,
                    client,
                    data,
                    id: meta.id.clone(),
                    // From the releases table the diff follows upgrades; a
                    // history row stays on its revision.
                    revision: (!latest).then_some(meta.revision),
                };
                (Content::Diff(old), Some(follow))
            }
        };
        self.push_helm_detail(release, content, follow);
        let scope = Scope::Namespace(meta.id.namespace.clone()).into();
        self.record(Target::HelmPage { meta, page }, scope);
    }
}
