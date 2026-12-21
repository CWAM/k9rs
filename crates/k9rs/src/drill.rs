//! What Enter does on a row: the drill-down mapping.

use std::collections::BTreeMap;

use k9rs_core::Gvr;
use serde_json::Value;

/// Client-side restriction applied to a watched list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RowFilter {
    /// Everything.
    #[default]
    None,
    /// Objects whose labels match this selector string.
    Labels(String),
    /// Pods scheduled on this node (`spec.nodeName`).
    Node(String),
    /// Objects owned (`ownerReferences`) by this name.
    Owner(String),
}

/// Where Enter leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drill {
    /// Container list of one pod.
    Containers {
        /// Pod namespace.
        namespace: String,
        /// Pod name.
        name: String,
    },
    /// Another kind filtered by `filter`, in `namespace` (if namespaced).
    Kind {
        /// Resource to show (alias understood by discovery).
        show: String,
        /// Namespace to scope to.
        namespace: Option<String>,
        /// Restriction.
        filter: RowFilter,
    },
    /// Switch the active namespace and show pods.
    Namespace(String),
    /// Show the custom resources of a CRD.
    CustomResources(Gvr),
}

/// `matchLabels` + simple `matchExpressions` of a selector object → `k=v,k in (a,b)` string.
pub fn selector_string(sel: &Value) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(m) = sel.get("matchLabels").and_then(Value::as_object) {
        for (k, v) in m {
            parts.push(format!("{k}={}", v.as_str().unwrap_or_default()));
        }
    }
    if let Some(exprs) = sel.get("matchExpressions").and_then(Value::as_array) {
        for e in exprs {
            let key = e.get("key").and_then(Value::as_str)?;
            let vals: Vec<&str> = e
                .get("values")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            match e.get("operator").and_then(Value::as_str)? {
                "In" => parts.push(format!("{key} in ({})", vals.join(","))),
                "NotIn" => parts.push(format!("{key} notin ({})", vals.join(","))),
                "Exists" => parts.push(key.to_owned()),
                "DoesNotExist" => parts.push(format!("!{key}")),
                _ => return None,
            }
        }
    }
    if parts.is_empty() {
        // A plain `key: value` map (services).
        let m = sel.as_object()?;
        if m.values().all(Value::is_string) {
            for (k, v) in m {
                parts.push(format!("{k}={}", v.as_str().unwrap_or_default()));
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

fn str_at<'a>(obj: &'a Value, ptr: &str) -> Option<&'a str> {
    obj.pointer(ptr).and_then(Value::as_str)
}

/// Decide what Enter does on `obj` of kind `gvr`.
pub fn drill(gvr: &Gvr, obj: &Value) -> Option<Drill> {
    let ns = str_at(obj, "/metadata/namespace").map(str::to_owned);
    let name = str_at(obj, "/metadata/name")?.to_owned();
    let pods = |filter| {
        Some(Drill::Kind {
            show: "pods".into(),
            namespace: ns.clone(),
            filter,
        })
    };
    match (gvr.group.as_str(), gvr.resource.as_str()) {
        ("", "pods") => Some(Drill::Containers {
            namespace: ns?,
            name,
        }),
        ("apps", "deployments" | "statefulsets" | "daemonsets" | "replicasets")
        | ("batch", "jobs") => {
            let sel = selector_string(obj.pointer("/spec/selector")?)?;
            pods(RowFilter::Labels(sel))
        }
        ("", "services") => {
            let sel = selector_string(obj.pointer("/spec/selector")?)?;
            pods(RowFilter::Labels(sel))
        }
        ("batch", "cronjobs") => Some(Drill::Kind {
            show: "jobs".into(),
            namespace: ns,
            filter: RowFilter::Owner(name),
        }),
        ("", "nodes") => Some(Drill::Kind {
            show: "pods".into(),
            namespace: None,
            filter: RowFilter::Node(name),
        }),
        ("", "namespaces") => Some(Drill::Namespace(name)),
        ("apiextensions.k8s.io", "customresourcedefinitions") => {
            crd_target(obj).map(Drill::CustomResources)
        }
        _ => None,
    }
}

/// The served (preferring storage) version GVR of a CRD object.
pub fn crd_target(crd: &Value) -> Option<Gvr> {
    let group = str_at(crd, "/spec/group")?;
    let plural = str_at(crd, "/spec/names/plural")?;
    let versions = crd.pointer("/spec/versions")?.as_array()?;
    let pick = versions
        .iter()
        .find(|v| v.get("storage").and_then(Value::as_bool) == Some(true))
        .or_else(|| {
            versions
                .iter()
                .find(|v| v.get("served").and_then(Value::as_bool) == Some(true))
        })?;
    Some(Gvr::new(group, str_at(pick, "/name")?, plural))
}

/// Does `obj` pass the client-side `filter`?
pub fn row_matches(filter: &RowFilter, obj: &Value) -> bool {
    match filter {
        RowFilter::None => true,
        RowFilter::Labels(sel) => {
            let labels: BTreeMap<String, String> = obj
                .pointer("/metadata/labels")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            k9rs_filter::LabelSelector::parse(sel).is_ok_and(|s| s.matches(&labels))
        }
        RowFilter::Node(n) => str_at(obj, "/spec/nodeName") == Some(n),
        RowFilter::Owner(n) => obj
            .pointer("/metadata/ownerReferences")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|o| str_at(o, "/name") == Some(n))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pod_goes_to_containers() {
        let o = json!({"metadata":{"name":"p","namespace":"ns"}});
        assert_eq!(
            drill(&Gvr::pods(), &o),
            Some(Drill::Containers {
                namespace: "ns".into(),
                name: "p".into()
            })
        );
    }

    #[test]
    fn deployment_goes_to_pods_by_selector() {
        let o = json!({"metadata":{"name":"d","namespace":"ns"},
            "spec":{"selector":{"matchLabels":{"app":"web"},"matchExpressions":[
                {"key":"tier","operator":"In","values":["a","b"]}]}}});
        let Some(Drill::Kind {
            show,
            namespace,
            filter,
        }) = drill(&Gvr::deployments(), &o)
        else {
            panic!("no drill")
        };
        assert_eq!(show, "pods");
        assert_eq!(namespace.as_deref(), Some("ns"));
        assert_eq!(filter, RowFilter::Labels("app=web,tier in (a,b)".into()));
        let pod = json!({"metadata":{"labels":{"app":"web","tier":"a"}}});
        assert!(row_matches(&filter, &pod));
        assert!(!row_matches(
            &filter,
            &json!({"metadata":{"labels":{"app":"web"}}})
        ));
    }

    #[test]
    fn service_uses_plain_selector() {
        let o = json!({"metadata":{"name":"s","namespace":"ns"},"spec":{"selector":{"app":"x"}}});
        assert!(matches!(drill(&Gvr::services(), &o),
            Some(Drill::Kind { filter: RowFilter::Labels(s), .. }) if s == "app=x"));
    }

    #[test]
    fn node_namespace_crd_cronjob() {
        let n = json!({"metadata":{"name":"n1"}});
        let Some(Drill::Kind {
            filter, namespace, ..
        }) = drill(&Gvr::nodes(), &n)
        else {
            panic!()
        };
        assert_eq!(filter, RowFilter::Node("n1".into()));
        assert!(namespace.is_none());
        assert!(row_matches(&filter, &json!({"spec":{"nodeName":"n1"}})));
        assert!(!row_matches(&filter, &json!({"spec":{"nodeName":"n2"}})));
        assert_eq!(
            drill(
                &Gvr::namespaces(),
                &json!({"metadata":{"name":"kube-system"}})
            ),
            Some(Drill::Namespace("kube-system".into()))
        );
        let crd = json!({"metadata":{"name":"x.g.io"},"spec":{"group":"g.io","names":{"plural":"xs"},
            "versions":[{"name":"v1","served":true,"storage":false},{"name":"v2","served":true,"storage":true}]}});
        assert_eq!(
            drill(&Gvr::crds(), &crd),
            Some(Drill::CustomResources(Gvr::new("g.io", "v2", "xs")))
        );
        let cj = json!({"metadata":{"name":"c","namespace":"a"}});
        assert!(matches!(drill(&Gvr::cronjobs(), &cj),
            Some(Drill::Kind { filter: RowFilter::Owner(o), .. }) if o == "c"));
    }

    #[test]
    fn nothing_to_drill() {
        assert_eq!(
            drill(
                &Gvr::configmaps(),
                &json!({"metadata":{"name":"c","namespace":"a"}})
            ),
            None
        );
    }
}
