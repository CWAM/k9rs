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
    pub(super) fn reopen_object(
        &mut self,
        gvr: Gvr,
        namespace: Option<String>,
        name: String,
        view: ObjectView,
    ) {
        let Some(live) = &self.live else { return };
        let client = live.session.client().clone();
        let kind = live.discovery.get(&gvr).map(|i| i.kind.clone());
        let key = namespace
            .as_ref()
            .map_or_else(|| name.clone(), |ns| format!("{ns}/{name}"));
        let get = {
            let gvr = gvr.clone();
            let describe = view == ObjectView::Describe;
            async move {
                let obj = fetch::get_object(&client, &gvr, namespace.as_deref(), &name)
                    .await
                    .map_err(|e| e.to_string())?;
                let related = if describe {
                    fetch::describe_related(&client, &gvr, kind.as_deref(), &obj).await
                } else {
                    Related::default()
                };
                Ok::<_, String>((obj, related))
            }
        };
        self.fetch(get, move |c, got| {
            Box::pin(async move {
                match got {
                    Ok((obj, related)) => c.show_again(gvr, &obj, related, &key, view).await,
                    Err(e) => c.err(e),
                }
            })
        });
    }

    async fn show_again(
        &mut self,
        gvr: Gvr,
        obj: &Value,
        related: Related,
        key: &str,
        view: ObjectView,
    ) {
        match view.clone() {
            ObjectView::Yaml { decoded } => {
                let title = if decoded { "decoded" } else { "yaml" };
                let title = format!("{title} {key}");
                self.push_detail(title, gvr.clone(), obj, Intent::Yaml, decoded, related);
                self.record_object(&gvr, obj, view);
            }
            ObjectView::Describe => {
                let title = format!("describe {key}");
                self.push_detail(title, gvr.clone(), obj, Intent::Describe, false, related);
                self.record_object(&gvr, obj, view);
            }
            ObjectView::Logs {
                container,
                previous,
            } => self.open_logs(&gvr, obj, container, previous).await,
        }
    }

    /// Show one page of a release revision, and remember it.
    pub(super) fn show_helm_page(&mut self, data: SharedHelm, meta: ReleaseMeta, page: HelmPage) {
        let Some(live) = &self.live else { return };
        let client = live.session.client().clone();
        let mgr = live.session.reflectors().clone();
        let get = {
            let (client, data) = (client.clone(), data.clone());
            let (meta, page) = (meta.clone(), page.clone());
            async move {
                let release = helm_view::load(&client, &data, &meta).await?;
                let old = match &page {
                    HelmPage::Diff { old, .. } => Some(helm_view::load(&client, &data, old).await?),
                    _ => None,
                };
                Ok::<_, String>((release, old))
            }
        };
        self.fetch(get, move |c, got| {
            Box::pin(async move {
                let (release, old) = match got {
                    Ok(got) => got,
                    Err(e) => return c.err(e),
                };
                let (content, follow) = match (&page, old) {
                    (HelmPage::Manifest, _) => (Content::Manifest, None),
                    (HelmPage::Notes, _) => (Content::Notes, None),
                    (HelmPage::Diff { latest, .. }, Some(old)) => {
                        let follow = DiffSource {
                            mgr,
                            client,
                            data,
                            id: meta.id.clone(),
                            // From the releases table the diff follows
                            // upgrades; a history row stays on its revision.
                            revision: (!latest).then_some(meta.revision),
                        };
                        (Content::Diff(old), Some(follow))
                    }
                    _ => (Content::Values { all: false }, None),
                };
                c.push_helm_detail(release, content, follow);
                let scope = Scope::Namespace(meta.id.namespace.clone()).into();
                c.record(Target::HelmPage { meta, page }, scope);
            })
        });
    }
}
