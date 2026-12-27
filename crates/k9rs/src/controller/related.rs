//! From a row to the objects related to it: k9s' `o`, `f`, `shift-j` and `z`.

use k9rs_core::json::str_at;
use k9rs_core::{Gvr, Scope};
use k9rs_filter::selector_string;
use k9rs_tui::{DialogValue, PickerDialog};
use serde_json::Value;

use super::AppController;
use crate::command::NsArg;
use crate::drill::RowFilter;
use crate::pf;

/// Where `shift-j` can lead from `obj`: to its controlling owner, or, when no
/// owner is the controller, to any of them (k9s asks among all owners).
fn owners(obj: &Value) -> Vec<Owner> {
    let all = obj.pointer("/metadata/ownerReferences");
    let all: Vec<&Value> = all
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let controller = all
        .iter()
        .find(|o| o.get("controller").and_then(Value::as_bool) == Some(true));
    controller
        .map_or_else(|| all.clone(), |c| vec![*c])
        .into_iter()
        .filter_map(|o| {
            Some(Owner {
                api_version: str_at(o, "/apiVersion")?.to_owned(),
                kind: str_at(o, "/kind")?.to_owned(),
                name: str_at(o, "/name")?.to_owned(),
            })
        })
        .collect()
}

/// One entry of `ownerReferences`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Owner {
    api_version: String,
    kind: String,
    name: String,
}

/// The list filter that leaves the object called `name`.
fn named(name: &str) -> RowFilter {
    RowFilter::Selectors {
        labels: String::new(),
        fields: format!("metadata.name={name}"),
    }
}

impl AppController {
    /// `o` on a pod: the node it runs on.
    pub(super) async fn show_node(&mut self, pod: &Value) {
        let Some(node) = str_at(pod, "/spec/nodeName") else {
            self.err("no node assigned");
            return;
        };
        let filter = named(node);
        self.open_alias("nodes", None, Some(filter), None, None)
            .await;
    }

    /// `shift-j`: the object's owner, by name in its own table; a picker when
    /// there are several and none of them is the controller.
    pub(super) fn jump_owner(&mut self, obj: &Value) {
        let namespace = str_at(obj, "/metadata/namespace").map(str::to_owned);
        let mut owners = owners(obj);
        match owners.len() {
            0 => self.err("no owner found"),
            1 => self.open_owner(&owners.remove(0), namespace),
            _ => {
                let items = owners
                    .iter()
                    .map(|o| format!("{}: {}", o.kind, o.name))
                    .collect();
                let (io, _) = self.svc.flow_holding_keys();
                let get = async move {
                    let picked = io.ask(PickerDialog::new("Jump to", items)).await;
                    io.idle();
                    picked
                };
                self.fetch(get, move |c, picked| {
                    Box::pin(async move {
                        if let Some(DialogValue::Picked(i)) = picked
                            && let Some(owner) = owners.get(i)
                        {
                            c.open_owner(owner, namespace);
                        }
                    })
                });
            }
        }
    }

    fn open_owner(&mut self, owner: &Owner, namespace: Option<String>) {
        let Owner {
            api_version,
            kind,
            name,
        } = owner;
        let group = api_version.rsplit_once('/').map_or("", |(g, _)| g);
        let Some(live) = &self.live else { return };
        let gvr: Option<(Gvr, bool)> = live
            .discovery
            .iter()
            .filter(|(g, i)| g.group == group && i.kind == *kind)
            .max_by_key(|(_, i)| i.preferred)
            .map(|(g, i)| (g.clone(), i.namespaced));
        let Some((gvr, namespaced)) = gvr else {
            self.err(format!("the server does not list {kind} ({api_version})"));
            return;
        };
        let scope = match namespace {
            Some(ns) if namespaced => Scope::Namespace(ns),
            _ => Scope::Cluster,
        };
        self.open_table(gvr, scope, named(name), None, None);
    }

    /// `z` on a deployment: the replica sets its selector matches.
    pub(super) async fn show_replica_sets(&mut self, deployment: &Value) {
        let selector = deployment
            .pointer("/spec/selector")
            .and_then(selector_string);
        let Some(selector) = selector else {
            self.err("the deployment has no selector");
            return;
        };
        let ns = str_at(deployment, "/metadata/namespace").map(|n| NsArg::Named(n.to_owned()));
        let filter = Some(RowFilter::Labels(selector));
        self.open_alias("replicasets", ns, filter, None, None).await;
    }

    /// `f`: the `:pf` view, when the row has a forward (`container` in a
    /// container list, where `obj` is the pod).
    pub(super) fn show_forwards(&mut self, gvr: &Gvr, obj: &Value, container: Option<&str>) {
        let namespace = str_at(obj, "/metadata/namespace").unwrap_or_default();
        let name = str_at(obj, "/metadata/name").unwrap_or_default();
        let held = self.live.as_ref().is_some_and(|l| {
            let forwards = l.forwards.forwards();
            match container {
                Some(c) => forwards.holds(&pf::container_resource(name), namespace, c),
                None => forwards.holds(&gvr.resource, namespace, name),
            }
        });
        if held {
            self.push_forwards();
        } else {
            self.act(k9rs_core::Action::Status("no port-forward defined".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_controlling_owner_wins_and_without_one_all_are_offered() {
        let owner = |name: &str, controller: bool| json!({"apiVersion": "v1", "kind": "K", "name": name, "controller": controller});
        let names = |refs: Value| {
            let obj = json!({"metadata": {"ownerReferences": refs}});
            let found = owners(&obj).into_iter().map(|o| o.name);
            found.collect::<Vec<_>>()
        };
        assert_eq!(names(json!([owner("a", false), owner("b", true)])), ["b"]);
        assert_eq!(
            names(json!([owner("a", false), owner("b", false)])),
            ["a", "b"]
        );
        assert_eq!(names(json!([owner("a", false)])), ["a"]);
        let found = owners(&json!({"metadata": {}}));
        assert!(found.is_empty(), "{found:?}");
    }
}
