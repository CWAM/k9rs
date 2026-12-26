//! From a row to the objects related to it: k9s' `o`, `f`, `shift-j` and `z`.

use k9rs_core::json::str_at;
use k9rs_core::{Gvr, Scope};
use k9rs_filter::selector_string;
use serde_json::Value;

use super::AppController;
use crate::command::NsArg;
use crate::drill::RowFilter;
use crate::pf;

/// The owner `shift-j` goes to: the controlling one, else the first.
fn owner(obj: &Value) -> Option<&Value> {
    let owners = obj.pointer("/metadata/ownerReferences")?.as_array()?;
    owners
        .iter()
        .find(|o| o.get("controller").and_then(Value::as_bool) == Some(true))
        .or_else(|| owners.first())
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

    /// `shift-j`: the object's owner, by name in its own table.
    pub(super) async fn jump_owner(&mut self, obj: &Value) {
        let found = owner(obj).and_then(|o| {
            Some((
                str_at(o, "/apiVersion")?,
                str_at(o, "/kind")?,
                str_at(o, "/name")?,
            ))
        });
        let Some((api_version, kind, name)) = found else {
            self.err("no owner found");
            return;
        };
        let group = api_version.rsplit_once('/').map_or("", |(g, _)| g);
        let Some(live) = &self.live else { return };
        let gvr: Option<(Gvr, bool)> = live
            .discovery
            .iter()
            .filter(|(g, i)| g.group == group && i.kind == kind)
            .max_by_key(|(_, i)| i.preferred)
            .map(|(g, i)| (g.clone(), i.namespaced));
        let Some((gvr, namespaced)) = gvr else {
            self.err(format!("the server does not list {kind} ({api_version})"));
            return;
        };
        let scope = match str_at(obj, "/metadata/namespace") {
            Some(ns) if namespaced => Scope::Namespace(ns.to_owned()),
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
    fn the_controlling_owner_wins() {
        let obj = json!({"metadata": {"ownerReferences": [
            {"name": "a"}, {"name": "b", "controller": true}]}});
        assert_eq!(owner(&obj).map(|o| &o["name"]), Some(&json!("b")));
        let obj = json!({"metadata": {"ownerReferences": [{"name": "a"}]}});
        assert_eq!(owner(&obj).map(|o| &o["name"]), Some(&json!("a")));
        assert_eq!(owner(&json!({"metadata": {}})), None);
    }
}
