//! The set of resources the fake server serves: built-ins plus CRD-derived ones.

use serde_json::Value;

/// One served resource version (one row of API discovery).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Res {
    /// API group (`""` = core).
    pub group: String,
    /// API version.
    pub version: String,
    /// Plural name, e.g. `pods`.
    pub plural: String,
    /// Kind, e.g. `Pod`.
    pub kind: String,
    /// Singular name.
    pub singular: String,
    /// Namespaced?
    pub namespaced: bool,
    /// Short names.
    pub short: Vec<String>,
    /// Categories.
    pub cats: Vec<String>,
    /// Supported verbs.
    pub verbs: Vec<String>,
    /// Stored in the object store? (`false` for virtual resources like metrics.)
    pub stored: bool,
}

impl Res {
    /// `apiVersion` string.
    pub fn api_version(&self) -> String {
        if self.group.is_empty() {
            self.version.clone()
        } else {
            format!("{}/{}", self.group, self.version)
        }
    }
}

const FULL: &[&str] = &[
    "create",
    "delete",
    "deletecollection",
    "get",
    "list",
    "patch",
    "update",
    "watch",
];

type Row = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    bool,
    &'static [&'static str],
    &'static [&'static str],
);

#[rustfmt::skip]
const BUILTIN: &[Row] = &[
    ("", "v1", "namespaces", "Namespace", "namespace", false, &["ns"], &[]),
    ("", "v1", "nodes", "Node", "node", false, &["no"], &[]),
    ("", "v1", "pods", "Pod", "pod", true, &["po"], &["all"]),
    ("", "v1", "services", "Service", "service", true, &["svc"], &["all"]),
    ("", "v1", "configmaps", "ConfigMap", "configmap", true, &["cm"], &[]),
    ("", "v1", "secrets", "Secret", "secret", true, &[], &[]),
    ("", "v1", "events", "Event", "event", true, &["ev"], &[]),
    ("", "v1", "serviceaccounts", "ServiceAccount", "serviceaccount", true, &["sa"], &[]),
    ("", "v1", "endpoints", "Endpoints", "endpoints", true, &["ep"], &[]),
    ("", "v1", "persistentvolumeclaims", "PersistentVolumeClaim", "persistentvolumeclaim", true, &["pvc"], &[]),
    ("apps", "v1", "deployments", "Deployment", "deployment", true, &["deploy"], &["all"]),
    ("apps", "v1", "replicasets", "ReplicaSet", "replicaset", true, &["rs"], &["all"]),
    ("apps", "v1", "statefulsets", "StatefulSet", "statefulset", true, &["sts"], &["all"]),
    ("apps", "v1", "daemonsets", "DaemonSet", "daemonset", true, &["ds"], &["all"]),
    ("batch", "v1", "jobs", "Job", "job", true, &[], &["all"]),
    ("batch", "v1", "cronjobs", "CronJob", "cronjob", true, &["cj"], &["all"]),
    ("rbac.authorization.k8s.io", "v1", "roles", "Role", "role", true, &[], &[]),
    ("rbac.authorization.k8s.io", "v1", "rolebindings", "RoleBinding", "rolebinding", true, &[], &[]),
    ("rbac.authorization.k8s.io", "v1", "clusterroles", "ClusterRole", "clusterrole", false, &[], &[]),
    ("rbac.authorization.k8s.io", "v1", "clusterrolebindings", "ClusterRoleBinding", "clusterrolebinding", false, &[], &[]),
    ("discovery.k8s.io", "v1", "endpointslices", "EndpointSlice", "endpointslice", true, &[], &[]),
    ("coordination.k8s.io", "v1", "leases", "Lease", "lease", true, &[], &[]),
    ("networking.k8s.io", "v1", "ingresses", "Ingress", "ingress", true, &["ing"], &[]),
    ("apiextensions.k8s.io", "v1", "customresourcedefinitions", "CustomResourceDefinition", "customresourcedefinition", false, &["crd", "crds"], &[]),
];

/// Built-in resources plus the virtual metrics / authorization ones.
pub fn builtin() -> Vec<Res> {
    let mut out: Vec<Res> = BUILTIN
        .iter()
        .map(|(g, v, p, k, s, ns, short, cats)| Res {
            group: (*g).into(),
            version: (*v).into(),
            plural: (*p).into(),
            kind: (*k).into(),
            singular: (*s).into(),
            namespaced: *ns,
            short: short.iter().map(|s| (*s).into()).collect(),
            cats: cats.iter().map(|s| (*s).into()).collect(),
            verbs: FULL.iter().map(|s| (*s).into()).collect(),
            stored: true,
        })
        .collect();
    let virt = |g: &str, v: &str, p: &str, k: &str, ns: bool, verbs: &[&str]| Res {
        group: g.into(),
        version: v.into(),
        plural: p.into(),
        kind: k.into(),
        singular: String::new(),
        namespaced: ns,
        short: vec![],
        cats: vec![],
        verbs: verbs.iter().map(|s| (*s).into()).collect(),
        stored: false,
    };
    out.push(virt(
        "metrics.k8s.io",
        "v1beta1",
        "pods",
        "PodMetrics",
        true,
        &["get", "list"],
    ));
    out.push(virt(
        "metrics.k8s.io",
        "v1beta1",
        "nodes",
        "NodeMetrics",
        false,
        &["get", "list"],
    ));
    for (p, k) in [
        ("selfsubjectaccessreviews", "SelfSubjectAccessReview"),
        ("selfsubjectrulesreviews", "SelfSubjectRulesReview"),
        ("subjectaccessreviews", "SubjectAccessReview"),
    ] {
        out.push(virt("authorization.k8s.io", "v1", p, k, false, &["create"]));
    }
    out
}

/// Resources a CRD object defines (one per served version).
pub fn from_crd(crd: &Value) -> Vec<Res> {
    let spec = &crd["spec"];
    let (Some(group), Some(plural), Some(kind)) = (
        spec["group"].as_str(),
        spec.pointer("/names/plural").and_then(Value::as_str),
        spec.pointer("/names/kind").and_then(Value::as_str),
    ) else {
        return vec![];
    };
    let strs = |p: &str| -> Vec<String> {
        spec.pointer(p)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let singular = spec
        .pointer("/names/singular")
        .and_then(Value::as_str)
        .map_or_else(|| kind.to_lowercase(), String::from);
    let namespaced = spec["scope"].as_str() != Some("Cluster");
    spec["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["served"].as_bool().unwrap_or(true))
        .filter_map(|v| v["name"].as_str())
        .map(|version| Res {
            group: group.into(),
            version: version.into(),
            plural: plural.into(),
            kind: kind.into(),
            singular: singular.clone(),
            namespaced,
            short: strs("/names/shortNames"),
            cats: strs("/names/categories"),
            verbs: FULL.iter().map(|s| (*s).into()).collect(),
            stored: true,
        })
        .collect()
}
