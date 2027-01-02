//! A row was chosen: reading its object and showing what was asked for.

use std::sync::{Arc, PoisonError};

use k9rs_core::{Action, Gvr, PackedObject, Related, Scope};
use k9rs_kube::fetch;
use k9rs_resources::Registry;
use serde_json::Value;

use super::{AppController, RowRef, Special, ViewKind, ViewState};
use crate::command::NsArg;
use crate::drill::{Drill, RowFilter};
use crate::history::ObjectView;
use crate::msg::Intent;
use crate::{cluster, drill, logs, secret};

impl AppController {
    // ------------------------------------------------------------- selection

    pub(super) async fn select(&mut self, key: &str, intent: Intent) {
        let Some(top) = self.views.last() else { return };
        if matches!(top.kind, ViewKind::Tree) {
            self.node_select(key, intent).await;
            return;
        }
        if !matches!(top.kind, ViewKind::Table) {
            return;
        }
        let name_part = key.rsplit_once('/').map_or(key, |(_, n)| n).to_owned();
        // Rows of mixed views say which kind they are: `<gvr>|ns/name`.
        let (row_kind, key) = key
            .split_once('|')
            .map_or((None, key), |(g, k)| (Some(g), k));
        match top.special {
            Special::Contexts => {
                if intent == Intent::Drill {
                    self.switch_context(key, None);
                }
                return;
            }
            Special::Aliases => {
                if intent == Intent::Drill {
                    self.open_alias(&name_part, None, None, None, None);
                }
                return;
            }
            Special::Helm => {
                self.helm_select(key, intent);
                return;
            }
            Special::Forwards => return,
            // Help rows are text, not objects.
            Special::Help => return,
            Special::Warnings => {
                if intent == Intent::Drill {
                    self.open_problem(&name_part);
                }
                return;
            }
            Special::History => {
                if intent == Intent::Drill
                    && let Some(place) = key.parse().ok().and_then(|i: usize| top.listed.get(i))
                {
                    let place = place.clone();
                    self.history_jump(place);
                }
                return;
            }
            Special::UsedBy => {
                // The key is `<gvr>|ns/name`, split above.
                if let Some(kind) = row_kind
                    && intent == Intent::Drill
                    && let Some((ns, name)) = key.split_once('/')
                {
                    self.open_user(kind, ns, name);
                }
                return;
            }
            Special::Events | Special::Mixed | Special::None => {}
        }
        let (ns, name) = match key.split_once('/') {
            Some((ns, n)) => (Some(ns.to_owned()), n.to_owned()),
            None => (None, key.to_owned()),
        };
        let mut gvr = top.gvr.clone();
        let mut partial = top.partial;
        let in_containers = top.containers_of.is_some();
        let lookup = |s: &ViewState| -> Option<Arc<PackedObject>> {
            let st = s.store.lock().unwrap_or_else(PoisonError::into_inner);
            match &s.containers_of {
                // Container rows resolve to their pod.
                Some((pns, pname)) => st.get(&(Some(pns.clone()), pname.clone())).cloned(),
                None => st.get(&(ns.clone(), name.clone())).cloned(),
            }
        };
        let found = if let Some(kind) = row_kind {
            let at = (ns.clone(), name.clone());
            top.mixed
                .iter()
                .find(|(g, _)| g.to_string() == kind)
                .and_then(|(g, s)| {
                    gvr = g.clone();
                    s.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get(&at)
                        .cloned()
                })
        } else {
            top.store_lookup(&lookup)
        };
        if row_kind.is_some() {
            // Mixed views watch what their rows need, as tables do.
            partial = !crate::multi::needs_objects(self.descriptor(&gvr).as_deref());
        }
        // A partial store holds only what the rows show: GET the object.
        let obj = if partial {
            None
        } else {
            let Some(obj) = found else {
                self.err(format!("{key} is gone"));
                return;
            };
            Some(Arc::new(obj.value()))
        };
        let row = RowRef {
            gvr,
            namespace: ns,
            name,
            key: key.to_owned(),
            in_containers,
        };
        self.show(intent, row, obj).await;
    }

    /// Show what `intent` asks for of `row`. What is not at hand (`obj`, and
    /// what a description adds to it) is read first, in the background.
    pub(super) async fn show(&mut self, intent: Intent, row: RowRef, obj: Option<Arc<Value>>) {
        let describe = intent == Intent::Describe;
        if let Some(obj) = obj.clone().filter(|_| !describe) {
            self.open_intent(intent, row, obj, Related::default()).await;
            return;
        }
        let Some(live) = &self.live else { return };
        let client = live.session.client().clone();
        let kind = live.discovery.get(&row.gvr).map(|i| i.kind.clone());
        let get = {
            let (gvr, ns, name) = (row.gvr.clone(), row.namespace.clone(), row.name.clone());
            async move {
                let obj = if let Some(obj) = obj {
                    obj
                } else {
                    let ns = ns.as_deref();
                    Arc::new(cluster::fetch_object(&client, &gvr, ns, &name).await?)
                };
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
                    Ok((obj, related)) => c.open_intent(intent, row, obj, related).await,
                    Err(e) => c.err(e),
                }
            })
        });
    }

    /// Show what `intent` asks for of `obj`, the object of `row`.
    async fn open_intent(
        &mut self,
        intent: Intent,
        row: RowRef,
        obj: Arc<Value>,
        related: Related,
    ) {
        let RowRef {
            gvr,
            namespace: ns,
            key,
            in_containers,
            ..
        } = row;
        let key = key.as_str();
        // The name of the row, which in a container list is the container.
        let name = key.rsplit_once('/').map_or(key, |(_, n)| n).to_owned();
        match intent {
            Intent::Yaml | Intent::Describe => {
                let label = if intent == Intent::Yaml {
                    "yaml"
                } else {
                    "describe"
                };
                let view = if intent == Intent::Yaml {
                    ObjectView::Yaml { decoded: false }
                } else {
                    ObjectView::Describe
                };
                self.push_detail(
                    format!("{label} {key}"),
                    gvr.clone(),
                    &obj,
                    intent,
                    false,
                    related,
                );
                self.record_object(&gvr, &obj, view);
            }
            Intent::Decode => {
                if secret::is_secret(&gvr) {
                    self.push_detail(
                        format!("decoded {key}"),
                        gvr.clone(),
                        &obj,
                        Intent::Yaml,
                        true,
                        Related::default(),
                    );
                    self.record_object(&gvr, &obj, ObjectView::Yaml { decoded: true });
                } else {
                    self.act(Action::Status("x decodes secrets only".into()));
                }
            }
            Intent::Logs | Intent::PreviousLogs => {
                let previous = intent == Intent::PreviousLogs;
                let choices = (!in_containers && gvr.is_core() && gvr.resource == "pods")
                    .then(|| logs::container_choices(&obj))
                    .flatten();
                if let Some(containers) = choices {
                    self.pick_container(gvr, obj, containers, previous);
                } else {
                    let container = in_containers.then(|| name.clone());
                    self.open_logs(&gvr, &obj, container, previous).await;
                }
            }
            Intent::Drill => match self.cfg.jumps.get(&gvr.to_string()).cloned() {
                Some(rule) if !in_containers => self.jump(&rule, &obj),
                _ => self.do_drill(&gvr, &obj, ns),
            },
            Intent::Events => self.open_events(&gvr, &obj),
            // Copying needs only the clipboard; the root does it.
            Intent::Copy => {}
            Intent::ShowNode => self.show_node(&obj),
            Intent::ShowForwards => {
                self.show_forwards(&gvr, &obj, in_containers.then_some(name.as_str()));
            }
            Intent::JumpOwner => self.jump_owner(&obj),
            Intent::UsedBy => self.used_by(&gvr, &obj),
            Intent::ReplicaSets => self.show_replica_sets(&obj),
            // A container row is about its pod.
            Intent::Why if in_containers => self.why(&Gvr::pods(), Arc::unwrap_or_clone(obj)),
            Intent::Why => self.why(&gvr, Arc::unwrap_or_clone(obj)),
            Intent::Timeline if in_containers => self.timeline(&Gvr::pods(), &obj),
            Intent::Timeline => self.timeline(&gvr, &obj),
        }
    }

    fn do_drill(&mut self, gvr: &Gvr, obj: &Value, _ns: Option<String>) {
        match drill::drill(gvr, obj) {
            Some(Drill::Containers { namespace, name }) => {
                self.open_table(
                    Registry::containers_gvr(),
                    Scope::Namespace(namespace.clone()),
                    RowFilter::None,
                    Some((namespace, name)),
                    None,
                );
            }
            Some(Drill::Kind {
                show,
                namespace,
                filter,
            }) => {
                let ns = namespace.map(NsArg::Named).or(Some(NsArg::All));
                self.open_alias(&show, ns, Some(filter), None, None);
            }
            Some(Drill::Namespace(n)) => {
                self.use_namespace(Scope::Namespace(n));
                self.reset_views();
                self.open_alias("pods", None, None, None, None);
            }
            Some(Drill::CustomResources(g)) => {
                let scope = self.scope_for(&g, None);
                self.open_table(g, scope, RowFilter::None, None, None);
            }
            None => self.act(Action::Status("nothing to drill into".into())),
        }
    }
}

impl ViewState {
    fn store_lookup(
        &self,
        f: &dyn Fn(&ViewState) -> Option<Arc<PackedObject>>,
    ) -> Option<Arc<PackedObject>> {
        f(self)
    }
}
