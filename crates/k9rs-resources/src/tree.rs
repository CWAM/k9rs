//! Owner graph and tree projection (kubectl-tree / k9s xray style).
//!
//! [`OwnerGraph::build`] indexes raw objects and links them with four kinds of
//! edge:
//!
//! * [`EdgeKind::Owner`]: `metadata.ownerReferences`, controller or not. Matched
//!   by `uid`, falling back to `kind` + `name` in the same namespace.
//! * [`EdgeKind::Selects`]: a Service with a non-empty `spec.selector` to every
//!   Pod in its namespace whose labels contain the selector.
//! * [`EdgeKind::References`]: a Pod to the ConfigMaps, Secrets, PVCs and
//!   ServiceAccount it uses (volumes, `envFrom`, `env[].valueFrom`,
//!   `imagePullSecrets`); a PVC to its PV (`spec.volumeName`); an Ingress to the
//!   Services of its backends.
//!
//! Edges always point downwards: a parent lists the children it owns, selects or
//! references. [`OwnerGraph::tree_from`] walks them from a root. Only objects
//! passed to `build` take part; a reference to an object that was not supplied
//! is simply not drawn.

use k9rs_filter::labels_of;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use k9rs_core::{Gvr, Health, ObjectKey};
use serde_json::Value;

use crate::funcs::{Ctx, HealthReport, health_fn};

/// Deepest level [`OwnerGraph::tree_from`] descends to.
pub const MAX_DEPTH: usize = 32;

/// Most nodes one [`OwnerGraph::tree_from`] call will emit.
pub const MAX_NODES: usize = 10_000;

/// Resources whose objects have no namespace, so references to them resolve
/// cluster-wide.
const CLUSTER_SCOPED: &[&str] = &["persistentvolumes"];

/// How a child relates to its parent in a [`TreeNode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeKind {
    /// The child lists the parent in its `ownerReferences`.
    Owner,
    /// The parent is a Service whose selector matches the child Pod.
    Selects,
    /// The parent uses the child (volume, env, pull secret, PV, backend).
    References,
}

/// One node of a tree produced by [`OwnerGraph::tree_from`].
#[derive(Debug, Clone, PartialEq)]
pub struct TreeNode {
    /// Identity of the object.
    pub key: ObjectKey,
    /// Kind, from the object's `kind` or, when absent, its resource name.
    pub kind: String,
    /// Object name (same as `key.name`).
    pub name: String,
    /// Health from the kind's health function, [`Health::Unknown`] when none exists.
    pub status: Health,
    /// Downward children, sorted by edge kind, then kind, namespace and name.
    pub children: Vec<TreeNode>,
    /// How this node relates to its parent; `None` for the root.
    pub edge: Option<EdgeKind>,
}

#[derive(Debug)]
struct Node {
    id: String,
    gvr: Gvr,
    key: ObjectKey,
    kind: String,
    labels: BTreeMap<String, String>,
    selector: Option<BTreeMap<String, String>>,
    status: Health,
    owner_refs: usize,
    owned: bool,
}

/// An `ownerReferences` entry, reduced to what matching needs.
#[derive(Debug, Default)]
struct OwnerRef {
    uid: Option<String>,
    kind: Option<String>,
    name: Option<String>,
}

/// What one object links to, extracted once in [`OwnerGraph::build`].
#[derive(Debug, Default)]
struct Links {
    owners: Vec<OwnerRef>,
    /// Non-empty Service selector.
    selector: Option<BTreeMap<String, String>>,
    /// `(resource, name)` pairs this object references.
    refs: Vec<(&'static str, String)>,
}

type NameKey = (String, Option<String>, String);

/// Relationships between a set of Kubernetes objects.
#[derive(Debug, Default)]
pub struct OwnerGraph {
    nodes: Vec<Node>,
    by_id: HashMap<String, usize>,
    by_name: HashMap<NameKey, usize>,
    by_kind: HashMap<NameKey, usize>,
    children: Vec<Vec<(usize, EdgeKind)>>,
}

impl OwnerGraph {
    /// Index `objects`, each paired with its GVR, and link them.
    ///
    /// Objects without a name are skipped, and so is a second object with the same
    /// resource, namespace and name. Each node's id is its `metadata.uid`, or
    /// `resource/namespace/name` when the uid is missing.
    pub fn build<'a>(objects: impl IntoIterator<Item = (Gvr, &'a Value)>) -> Self {
        let mut g = Self::default();
        let mut links: Vec<Links> = Vec::new();
        for (gvr, obj) in objects {
            let Some(key) = ObjectKey::from_value(&Arc::new(gvr.clone()), obj) else {
                continue;
            };
            let name_key = (
                gvr.resource.clone(),
                key.namespace.clone(),
                key.name.clone(),
            );
            if g.by_name.contains_key(&name_key) {
                continue;
            }
            let id = uid_of(obj).unwrap_or_else(|| {
                format!(
                    "{}/{}/{}",
                    gvr.resource,
                    key.namespace.as_deref().unwrap_or(""),
                    key.name
                )
            });
            if g.by_id.contains_key(&id) {
                continue;
            }
            let idx = g.nodes.len();
            let kind = obj
                .get("kind")
                .and_then(Value::as_str)
                .map_or_else(|| gvr.resource.clone(), str::to_owned);
            g.by_id.insert(id.clone(), idx);
            g.by_name.insert(name_key, idx);
            g.by_kind.insert(
                (
                    kind.to_ascii_lowercase(),
                    key.namespace.clone(),
                    key.name.clone(),
                ),
                idx,
            );
            g.nodes.push(Node {
                id,
                labels: labels_of(obj),
                selector: None,
                status: health_for(&gvr, obj),
                gvr: gvr.clone(),
                key,
                kind,
                owner_refs: 0,
                owned: false,
            });
            g.children.push(Vec::new());
            let link = extract_links(&gvr.resource, obj);
            g.nodes[idx].selector = link.selector.clone();
            links.push(link);
        }
        g.link_owners(&mut links);
        g.link_selectors();
        g.link_references(&links);
        g.sort_children();
        g
    }

    /// Ids of every object of `gvr` (group and resource; the version is ignored),
    /// sorted by namespace and name. Use them as roots for [`Self::tree_from`].
    pub fn roots_for(&self, gvr: &Gvr) -> Vec<String> {
        let mut found: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|n| n.gvr.group == gvr.group && n.gvr.resource == gvr.resource)
            .collect();
        found.sort_by(|a, b| (&a.key.namespace, &a.key.name).cmp(&(&b.key.namespace, &b.key.name)));
        found.into_iter().map(|n| n.id.clone()).collect()
    }

    /// Ids of objects that declare owners but none of them is in the graph
    /// (for example a Pod whose ReplicaSet was deleted). They are not reachable
    /// from any other object's tree, so show them as roots.
    pub fn orphans(&self) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|n| n.owner_refs > 0 && !n.owned)
            .map(|n| n.id.clone())
            .collect()
    }

    /// The tree below the object with id `root_uid` (see [`Self::build`] for ids).
    ///
    /// Returns `None` for an unknown id. A child that is already on the path from
    /// the root is skipped, so ownership cycles terminate. The walk stops at
    /// [`MAX_DEPTH`] levels and after [`MAX_NODES`] nodes.
    pub fn tree_from(&self, root_uid: &str) -> Option<TreeNode> {
        let idx = *self.by_id.get(root_uid)?;
        let mut path = Vec::new();
        let mut budget = MAX_NODES;
        Some(self.build_node(idx, None, &mut path, &mut budget))
    }

    fn build_node(
        &self,
        idx: usize,
        edge: Option<EdgeKind>,
        path: &mut Vec<usize>,
        budget: &mut usize,
    ) -> TreeNode {
        *budget = budget.saturating_sub(1);
        path.push(idx);
        let mut children = Vec::new();
        if path.len() <= MAX_DEPTH {
            for &(child, kind) in &self.children[idx] {
                if *budget == 0 {
                    break;
                }
                if path.contains(&child) {
                    continue;
                }
                children.push(self.build_node(child, Some(kind), path, budget));
            }
        }
        path.pop();
        let node = &self.nodes[idx];
        TreeNode {
            key: node.key.clone(),
            kind: node.kind.clone(),
            name: node.key.name.clone(),
            status: node.status,
            children,
            edge,
        }
    }

    fn find(&self, resource: &str, ns: Option<&str>, name: &str) -> Option<usize> {
        self.by_name
            .get(&(resource.to_owned(), ns.map(str::to_owned), name.to_owned()))
            .copied()
    }

    fn add_edge(&mut self, parent: usize, child: usize, kind: EdgeKind) {
        if parent != child && !self.children[parent].contains(&(child, kind)) {
            self.children[parent].push((child, kind));
        }
    }

    fn link_owners(&mut self, links: &mut [Links]) {
        for (child, link) in links.iter_mut().enumerate() {
            let owners = std::mem::take(&mut link.owners);
            let ns = self.nodes[child].key.namespace.clone();
            self.nodes[child].owner_refs = owners.len();
            for owner in owners {
                let by_uid = owner
                    .uid
                    .as_deref()
                    .and_then(|u| self.by_id.get(u).copied());
                let parent = by_uid.or_else(|| {
                    let kind = owner.kind.as_deref()?.to_ascii_lowercase();
                    let name = owner.name?;
                    self.by_kind.get(&(kind, ns.clone(), name)).copied()
                });
                if let Some(parent) = parent {
                    self.add_edge(parent, child, EdgeKind::Owner);
                    self.nodes[child].owned = true;
                }
            }
        }
    }

    fn link_selectors(&mut self) {
        let pods: Vec<usize> = (0..self.nodes.len())
            .filter(|&i| self.nodes[i].gvr.resource == "pods")
            .collect();
        for svc in 0..self.nodes.len() {
            let Some(selector) = self.nodes[svc].selector.clone() else {
                continue;
            };
            let svc_ns = self.nodes[svc].key.namespace.clone();
            for &pod in &pods {
                let node = &self.nodes[pod];
                if node.key.namespace != svc_ns {
                    continue;
                }
                if selector.iter().all(|(k, v)| node.labels.get(k) == Some(v)) {
                    self.add_edge(svc, pod, EdgeKind::Selects);
                }
            }
        }
    }

    fn link_references(&mut self, links: &[Links]) {
        for (idx, link) in links.iter().enumerate() {
            for (resource, name) in &link.refs {
                let ns = if CLUSTER_SCOPED.contains(resource) {
                    None
                } else {
                    self.nodes[idx].key.namespace.as_deref()
                };
                if let Some(target) = self.find(resource, ns, name) {
                    self.add_edge(idx, target, EdgeKind::References);
                }
            }
        }
    }

    fn sort_children(&mut self) {
        let Self {
            nodes, children, ..
        } = self;
        for list in children.iter_mut() {
            list.sort_by(|a, b| {
                let (na, nb) = (&nodes[a.0], &nodes[b.0]);
                (a.1, &na.kind, &na.key.namespace, &na.key.name).cmp(&(
                    b.1,
                    &nb.kind,
                    &nb.key.namespace,
                    &nb.key.name,
                ))
            });
        }
    }
}

/// The `metadata.uid` of an object.
fn uid_of(obj: &Value) -> Option<String> {
    str_at(obj.get("metadata")?, "uid")
}

fn str_at(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(str::to_owned)
}

fn path_str(v: &Value, path: &[&str]) -> Option<String> {
    let mut cur = v;
    for segment in path {
        cur = cur.get(segment)?;
    }
    cur.as_str().map(str::to_owned)
}

/// The array under `key`, or nothing.
fn arr<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// The health function for a resource, if it has one.
fn health_fn_name(resource: &str) -> Option<&'static str> {
    Some(match resource {
        "pods" => "pod_health",
        "nodes" => "node_health",
        "deployments" => "deployment_health",
        "statefulsets" => "sts_health",
        "daemonsets" => "ds_health",
        "replicasets" => "rs_health",
        "jobs" => "job_health",
        "horizontalpodautoscalers" => "hpa_health",
        "poddisruptionbudgets" => "pdb_health",
        "persistentvolumeclaims" => "pvc_health",
        "persistentvolumes" => "pv_health",
        "namespaces" => "ns_health",
        "events" => "event_health",
        "customresourcedefinitions" => "crd_health",
        _ => return None,
    })
}

/// Health of one object via the registered health function, or `Unknown`.
fn health_for(gvr: &Gvr, obj: &Value) -> Health {
    let Some(func) = health_fn_name(&gvr.resource).and_then(health_fn) else {
        return Health::Unknown;
    };
    let report = HealthReport::ok();
    let ctx = Ctx {
        obj,
        metrics: None,
        pod_count: None,
        health: &report,
        cells: None,
        resources: None,
    };
    func(&ctx).health
}

fn extract_links(resource: &str, obj: &Value) -> Links {
    let mut links = Links {
        owners: arr(
            obj.get("metadata").unwrap_or(&Value::Null),
            "ownerReferences",
        )
        .map(|r| OwnerRef {
            uid: str_at(r, "uid"),
            kind: str_at(r, "kind"),
            name: str_at(r, "name"),
        })
        .collect(),
        ..Links::default()
    };
    let Some(spec) = obj.get("spec") else {
        return links;
    };
    match resource {
        "services" => {
            links.selector = spec
                .get("selector")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect::<BTreeMap<_, _>>()
                })
                .filter(|m| !m.is_empty());
        }
        "pods" => {
            let name = obj.pointer("/metadata/name").and_then(Value::as_str);
            links.refs = pod_refs(name.unwrap_or_default(), spec);
        }
        "statefulsets" => {
            let name = obj.pointer("/metadata/name").and_then(Value::as_str);
            links.refs = claim_template_refs(name.unwrap_or_default(), spec);
        }
        "persistentvolumeclaims" => {
            if let Some(pv) = str_at(spec, "volumeName") {
                links.refs.push(("persistentvolumes", pv));
            }
        }
        "ingresses" => links.refs = ingress_services(spec),
        _ => {}
    }
    links
}

/// Most replicas of a StatefulSet whose claims are linked.
const MAX_CLAIM_ORDINALS: u64 = 500;

/// The claims a StatefulSet creates from its `volumeClaimTemplates`:
/// `<template>-<set>-<ordinal>`.
fn claim_template_refs(set: &str, spec: &Value) -> Vec<(&'static str, String)> {
    let replicas = spec.get("replicas").and_then(Value::as_u64).unwrap_or(1);
    let start = spec
        .pointer("/ordinals/start")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let end = start.saturating_add(replicas.min(MAX_CLAIM_ORDINALS));
    arr(spec, "volumeClaimTemplates")
        .filter_map(|t| path_str(t, &["metadata", "name"]))
        .flat_map(|t| {
            (start..end).map(move |i| ("persistentvolumeclaims", format!("{t}-{set}-{i}")))
        })
        .collect()
}

/// Everything the spec of the Pod `pod` uses by name.
fn pod_refs(pod: &str, spec: &Value) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for vol in arr(spec, "volumes") {
        // A generic ephemeral volume is a claim named `<pod>-<volume>`.
        if vol.get("ephemeral").is_some()
            && let Some(n) = str_at(vol, "name")
        {
            out.push(("persistentvolumeclaims", format!("{pod}-{n}")));
        }
        if let Some(n) = path_str(vol, &["configMap", "name"]) {
            out.push(("configmaps", n));
        }
        if let Some(n) = path_str(vol, &["secret", "secretName"]) {
            out.push(("secrets", n));
        }
        if let Some(n) = path_str(vol, &["persistentVolumeClaim", "claimName"]) {
            out.push(("persistentvolumeclaims", n));
        }
        for src in vol
            .pointer("/projected/sources")
            .into_iter()
            .flat_map(arr_of)
        {
            if let Some(n) = path_str(src, &["configMap", "name"]) {
                out.push(("configmaps", n));
            }
            if let Some(n) = path_str(src, &["secret", "name"]) {
                out.push(("secrets", n));
            }
        }
    }
    for list in ["containers", "initContainers", "ephemeralContainers"] {
        for container in arr(spec, list) {
            for from in arr(container, "envFrom") {
                if let Some(n) = path_str(from, &["configMapRef", "name"]) {
                    out.push(("configmaps", n));
                }
                if let Some(n) = path_str(from, &["secretRef", "name"]) {
                    out.push(("secrets", n));
                }
            }
            for env in arr(container, "env") {
                if let Some(n) = path_str(env, &["valueFrom", "configMapKeyRef", "name"]) {
                    out.push(("configmaps", n));
                }
                if let Some(n) = path_str(env, &["valueFrom", "secretKeyRef", "name"]) {
                    out.push(("secrets", n));
                }
            }
        }
    }
    for pull in arr(spec, "imagePullSecrets") {
        if let Some(n) = str_at(pull, "name") {
            out.push(("secrets", n));
        }
    }
    let sa = str_at(spec, "serviceAccountName")
        .or_else(|| str_at(spec, "serviceAccount"))
        .unwrap_or_else(|| "default".to_owned());
    out.push(("serviceaccounts", sa));
    out
}

fn arr_of(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// Services named by an Ingress's default and per-path backends.
fn ingress_services(spec: &Value) -> Vec<(&'static str, String)> {
    let mut names = Vec::new();
    if let Some(n) = path_str(spec, &["defaultBackend", "service", "name"]) {
        names.push(n);
    }
    for rule in arr(spec, "rules") {
        for path in rule.pointer("/http/paths").into_iter().flat_map(arr_of) {
            if let Some(n) = path_str(path, &["backend", "service", "name"]) {
                names.push(n);
            }
        }
    }
    names.into_iter().map(|n| ("services", n)).collect()
}

#[cfg(test)]
mod tests {
    use k9rs_core::Gvr;
    use serde_json::{Value, json};

    use super::*;

    /// A namespaced object with a uid and a `spec`.
    #[allow(clippy::needless_pass_by_value)]
    fn obj(kind: &str, name: &str, ns: Option<&str>, uid: &str, spec: Value) -> Value {
        let mut meta = json!({"name": name, "uid": uid});
        if let Some(ns) = ns {
            meta["namespace"] = json!(ns);
        }
        json!({"apiVersion": "v1", "kind": kind, "metadata": meta, "spec": spec})
    }

    fn owned_by(mut o: Value, owner_kind: &str, owner_name: &str, owner_uid: &str) -> Value {
        o["metadata"]["ownerReferences"] = json!([{
            "apiVersion": "v1", "kind": owner_kind, "name": owner_name,
            "uid": owner_uid, "controller": true
        }]);
        o
    }

    fn labelled(mut o: Value, labels: Value) -> Value {
        o["metadata"]["labels"] = labels;
        o
    }

    fn build(objects: &[(Gvr, Value)]) -> OwnerGraph {
        OwnerGraph::build(objects.iter().map(|(g, v)| (g.clone(), v)))
    }

    fn depth(n: &TreeNode) -> usize {
        1 + n.children.iter().map(depth).max().unwrap_or(0)
    }

    fn find<'a>(node: &'a TreeNode, name: &str) -> Option<&'a TreeNode> {
        if node.name == name {
            return Some(node);
        }
        node.children.iter().find_map(|c| find(c, name))
    }

    fn child_names(node: &TreeNode) -> Vec<&str> {
        node.children.iter().map(|c| c.name.as_str()).collect()
    }

    fn deployment_chain() -> Vec<(Gvr, Value)> {
        let dep = obj("Deployment", "web", Some("shop"), "d1", json!({}));
        let rs = owned_by(
            obj("ReplicaSet", "web-7f", Some("shop"), "rs1", json!({})),
            "Deployment",
            "web",
            "d1",
        );
        let pod = |name: &str, uid: &str| {
            owned_by(
                obj("Pod", name, Some("shop"), uid, json!({})),
                "ReplicaSet",
                "web-7f",
                "rs1",
            )
        };
        vec![
            (Gvr::deployments(), dep),
            (Gvr::replicasets(), rs),
            (Gvr::pods(), pod("web-7f-a", "p1")),
            (Gvr::pods(), pod("web-7f-b", "p2")),
        ]
    }

    #[test]
    fn deployment_replicaset_pod_chain() {
        let g = build(&deployment_chain());
        let root = g.tree_from("d1").expect("root");
        assert_eq!(root.edge, None);
        assert_eq!(root.kind, "Deployment");
        assert_eq!(child_names(&root), ["web-7f"]);
        let rs = &root.children[0];
        assert_eq!(rs.edge, Some(EdgeKind::Owner));
        assert_eq!(child_names(rs), ["web-7f-a", "web-7f-b"]);
        assert!(rs.children.iter().all(|p| p.children.is_empty()));
    }

    #[test]
    fn roots_for_lists_only_that_resource_sorted() {
        let g = build(&deployment_chain());
        assert_eq!(g.roots_for(&Gvr::deployments()), ["d1"]);
        assert_eq!(g.roots_for(&Gvr::pods()), ["p1", "p2"]);
        assert!(g.roots_for(&Gvr::jobs()).is_empty());
    }

    #[test]
    fn cronjob_job_pod_chain() {
        let cron = obj("CronJob", "backup", Some("ops"), "c1", json!({}));
        let job = owned_by(
            obj("Job", "backup-2026", Some("ops"), "j1", json!({})),
            "CronJob",
            "backup",
            "c1",
        );
        let pod = owned_by(
            obj("Pod", "backup-2026-x", Some("ops"), "p1", json!({})),
            "Job",
            "backup-2026",
            "j1",
        );
        let g = build(&[
            (Gvr::cronjobs(), cron),
            (Gvr::jobs(), job),
            (Gvr::pods(), pod),
        ]);
        let root = g.tree_from("c1").expect("root");
        let job = find(&root, "backup-2026").expect("job");
        assert_eq!(child_names(job), ["backup-2026-x"]);
    }

    #[test]
    fn statefulset_pods_reference_their_pvcs_and_pvs() {
        let sts = obj("StatefulSet", "db", Some("data"), "s1", json!({}));
        let pod = owned_by(
            obj(
                "Pod",
                "db-0",
                Some("data"),
                "p0",
                json!({"volumes": [{"name": "data",
                    "persistentVolumeClaim": {"claimName": "data-db-0"}}]}),
            ),
            "StatefulSet",
            "db",
            "s1",
        );
        let pvc = obj(
            "PersistentVolumeClaim",
            "data-db-0",
            Some("data"),
            "c0",
            json!({"volumeName": "pv-0"}),
        );
        let pv = obj("PersistentVolume", "pv-0", None, "v0", json!({}));
        let g = build(&[
            (Gvr::statefulsets(), sts),
            (Gvr::pods(), pod),
            (Gvr::persistentvolumeclaims(), pvc),
            (Gvr::persistentvolumes(), pv),
        ]);
        let root = g.tree_from("s1").expect("root");
        let pod = find(&root, "db-0").expect("pod");
        let pvc = find(&root, "data-db-0").expect("pvc");
        assert_eq!(pvc.edge, Some(EdgeKind::References));
        assert_eq!(child_names(pvc), ["pv-0"]);
        // No ServiceAccount object was supplied, so the implicit `default` is not drawn.
        assert_eq!(child_names(pod), ["data-db-0"]);
    }

    #[test]
    fn service_selects_matching_pods_only() {
        let svc = obj(
            "Service",
            "web",
            Some("shop"),
            "s1",
            json!({"selector": {"app": "web"}}),
        );
        let web = labelled(
            obj("Pod", "web-1", Some("shop"), "p1", json!({})),
            json!({"app": "web", "tier": "fe"}),
        );
        let db = labelled(
            obj("Pod", "db-1", Some("shop"), "p2", json!({})),
            json!({"app": "db"}),
        );
        let other_ns = labelled(
            obj("Pod", "web-2", Some("other"), "p3", json!({})),
            json!({"app": "web"}),
        );
        let g = build(&[
            (Gvr::services(), svc),
            (Gvr::pods(), web),
            (Gvr::pods(), db),
            (Gvr::pods(), other_ns),
        ]);
        let root = g.tree_from("s1").expect("root");
        assert_eq!(child_names(&root), ["web-1"]);
        assert_eq!(root.children[0].edge, Some(EdgeKind::Selects));
    }

    #[test]
    fn service_with_empty_selector_selects_nothing() {
        let svc = obj(
            "Service",
            "ext",
            Some("shop"),
            "s1",
            json!({"selector": {}}),
        );
        let pod = labelled(
            obj("Pod", "p", Some("shop"), "p1", json!({})),
            json!({"app": "x"}),
        );
        let g = build(&[(Gvr::services(), svc), (Gvr::pods(), pod)]);
        assert!(g.tree_from("s1").expect("root").children.is_empty());
    }

    #[test]
    fn pod_references_configmap_secret_and_service_account() {
        let pod = obj(
            "Pod",
            "app",
            Some("shop"),
            "p1",
            json!({
                "serviceAccountName": "app-sa",
                "volumes": [{"name": "tls", "secret": {"secretName": "tls-cert"}}],
                "containers": [{
                    "name": "web",
                    "envFrom": [{"configMapRef": {"name": "app-cfg"}}],
                    "env": [{"name": "PW", "valueFrom": {
                        "secretKeyRef": {"name": "db-creds", "key": "pw"}}}]
                }],
                "imagePullSecrets": [{"name": "regcred"}]
            }),
        );
        let refs = [
            (Gvr::configmaps(), "app-cfg"),
            (Gvr::secrets(), "tls-cert"),
            (Gvr::secrets(), "db-creds"),
            (Gvr::secrets(), "regcred"),
            (Gvr::serviceaccounts(), "app-sa"),
        ];
        let mut objects = vec![(Gvr::pods(), pod)];
        for (gvr, name) in refs {
            objects.push((
                gvr,
                obj("X", name, Some("shop"), &format!("u-{name}"), json!({})),
            ));
        }
        let g = build(&objects);
        let root = g.tree_from("p1").expect("root");
        let mut names = child_names(&root);
        names.sort_unstable();
        assert_eq!(
            names,
            ["app-cfg", "app-sa", "db-creds", "regcred", "tls-cert"]
        );
        assert!(
            root.children
                .iter()
                .all(|c| c.edge == Some(EdgeKind::References))
        );
    }

    #[test]
    fn pod_without_service_account_falls_back_to_default() {
        let pod = obj("Pod", "p", Some("shop"), "p1", json!({}));
        let sa = obj("ServiceAccount", "default", Some("shop"), "sa1", json!({}));
        let g = build(&[(Gvr::pods(), pod), (Gvr::serviceaccounts(), sa)]);
        assert_eq!(child_names(&g.tree_from("p1").expect("root")), ["default"]);
    }

    #[test]
    fn ingress_points_to_backend_services() {
        let ing = obj(
            "Ingress",
            "front",
            Some("shop"),
            "i1",
            json!({
                "defaultBackend": {"service": {"name": "fallback"}},
                "rules": [{"http": {"paths": [
                    {"backend": {"service": {"name": "web"}}},
                    {"backend": {"service": {"name": "api"}}}
                ]}}]
            }),
        );
        let svc = |n: &str| obj("Service", n, Some("shop"), &format!("s-{n}"), json!({}));
        let g = build(&[
            (Gvr::ingresses(), ing),
            (Gvr::services(), svc("web")),
            (Gvr::services(), svc("api")),
            (Gvr::services(), svc("fallback")),
        ]);
        let root = g.tree_from("i1").expect("root");
        let mut names = child_names(&root);
        names.sort_unstable();
        assert_eq!(names, ["api", "fallback", "web"]);
    }

    #[test]
    fn ownership_cycle_terminates() {
        let a = owned_by(
            obj("Foo", "a", Some("x"), "ua", json!({})),
            "Foo",
            "b",
            "ub",
        );
        let b = owned_by(
            obj("Foo", "b", Some("x"), "ub", json!({})),
            "Foo",
            "a",
            "ua",
        );
        let foo = Gvr::new("example.com", "v1", "foos");
        let g = build(&[(foo.clone(), a), (foo, b)]);
        let root = g.tree_from("ua").expect("root");
        assert_eq!(child_names(&root), ["b"]);
        assert!(
            root.children[0].children.is_empty(),
            "a is already on the path"
        );
    }

    #[test]
    fn self_owned_object_has_no_self_edge() {
        let a = owned_by(
            obj("Foo", "a", Some("x"), "ua", json!({})),
            "Foo",
            "a",
            "ua",
        );
        let g = build(&[(Gvr::new("example.com", "v1", "foos"), a)]);
        assert!(g.tree_from("ua").expect("root").children.is_empty());
    }

    #[test]
    fn orphan_with_missing_owner_is_reported_and_is_its_own_root() {
        let pod = owned_by(
            obj("Pod", "lost", Some("shop"), "p9", json!({})),
            "ReplicaSet",
            "gone",
            "rs-missing",
        );
        let g = build(&[(Gvr::pods(), pod)]);
        assert_eq!(g.orphans(), ["p9"]);
        let root = g.tree_from("p9").expect("root");
        assert_eq!(root.name, "lost");
        assert!(root.children.is_empty());
    }

    #[test]
    fn owner_matched_by_kind_and_name_when_uid_is_missing() {
        let rs = obj("ReplicaSet", "web-7f", Some("shop"), "rs1", json!({}));
        let mut pod = obj("Pod", "web-7f-a", Some("shop"), "p1", json!({}));
        pod["metadata"]["ownerReferences"] =
            json!([{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-7f"}]);
        let g = build(&[(Gvr::replicasets(), rs), (Gvr::pods(), pod)]);
        assert_eq!(
            child_names(&g.tree_from("rs1").expect("root")),
            ["web-7f-a"]
        );
        assert!(g.orphans().is_empty());
    }

    #[test]
    fn objects_without_uid_get_a_stable_fallback_id() {
        let mut pod = obj("Pod", "solo", Some("shop"), "", json!({}));
        pod["metadata"]
            .as_object_mut()
            .expect("object")
            .remove("uid");
        let g = build(&[(Gvr::pods(), pod)]);
        assert_eq!(g.roots_for(&Gvr::pods()), ["pods/shop/solo"]);
        assert!(g.tree_from("pods/shop/solo").is_some());
    }

    #[test]
    fn unknown_root_is_none_and_duplicates_are_skipped() {
        let dep = obj("Deployment", "web", Some("shop"), "d1", json!({}));
        let dup = obj("Deployment", "web", Some("shop"), "d2", json!({}));
        let g = build(&[(Gvr::deployments(), dep), (Gvr::deployments(), dup)]);
        assert!(g.tree_from("nope").is_none());
        assert_eq!(g.roots_for(&Gvr::deployments()), ["d1"]);
    }

    #[test]
    fn health_comes_from_the_kind_health_function() {
        let job = obj("Job", "j", Some("ops"), "j1", json!({}));
        let svc = obj("Service", "s", Some("ops"), "s1", json!({}));
        let g = build(&[(Gvr::jobs(), job), (Gvr::services(), svc)]);
        assert_eq!(g.tree_from("s1").expect("root").status, Health::Unknown);
        let job_node = g.tree_from("j1").expect("root");
        assert_ne!(job_node.status, Health::Unknown);
    }

    #[test]
    fn every_fixture_tree_is_within_limits() {
        let g = build(&deployment_chain());
        let t = g.tree_from("d1").expect("root");
        assert!(depth(&t) <= MAX_DEPTH);
    }

    #[test]
    fn ephemeral_and_claim_template_volumes_link_their_claims() {
        let meta = |name: &str| serde_json::json!({"name": name, "namespace": "n"});
        let pod = serde_json::json!({"kind": "Pod", "metadata": meta("web"),
            "spec": {"volumes": [{"name": "scratch", "ephemeral": {}}]}});
        let set = serde_json::json!({"kind": "StatefulSet", "metadata": meta("db"),
            "spec": {"replicas": 2, "volumeClaimTemplates": [{"metadata": {"name": "data"}}]}});
        let claims: Vec<Value> = ["web-scratch", "data-db-0", "data-db-1", "data-db-2"]
            .iter()
            .map(|n| serde_json::json!({"kind": "PersistentVolumeClaim", "metadata": meta(n)}))
            .collect();
        let pvc = Gvr::core("v1", "persistentvolumeclaims");
        let sets = Gvr::new("apps", "v1", "statefulsets");
        let graph = OwnerGraph::build(
            [(Gvr::pods(), &pod), (sets.clone(), &set)]
                .into_iter()
                .chain(claims.iter().map(|c| (pvc.clone(), c))),
        );
        let children = |gvr: &Gvr| {
            let tree = graph
                .tree_from(&graph.roots_for(gvr)[0])
                .expect("root is known");
            tree.children
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(children(&Gvr::pods()), ["web-scratch"]);
        assert_eq!(children(&sets), ["data-db-0", "data-db-1"]);
    }
}
