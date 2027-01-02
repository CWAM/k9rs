//! What Enter does on a row: the drill-down mapping.

use k9rs_core::Gvr;
use k9rs_core::json::str_at;
use k9rs_filter::selector_string;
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
    /// A custom jump's label and field selectors (either may be empty).
    Selectors {
        /// Label selector.
        labels: String,
        /// Field selector.
        fields: String,
    },
}

impl RowFilter {
    /// What `-l` and `--fields` of a command restrict to.
    #[must_use]
    pub fn of(labels: Option<&str>, fields: Option<&str>) -> Self {
        match (fields, labels) {
            (Some(fields), labels) => Self::Selectors {
                labels: labels.unwrap_or_default().to_owned(),
                fields: fields.to_owned(),
            },
            (None, Some(labels)) => Self::Labels(labels.to_owned()),
            (None, None) => Self::None,
        }
    }

    /// For a list whose rows carry metadata only: the part that can be tested
    /// on them, and the field selector the API server has to apply.
    pub fn split_server_fields(&self) -> (Self, &str) {
        match self {
            Self::Selectors { labels, fields } if !fields.is_empty() => (
                Self::Selectors {
                    labels: labels.clone(),
                    fields: String::new(),
                },
                fields,
            ),
            other => (other.clone(), ""),
        }
    }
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
        RowFilter::Labels(sel) => k9rs_filter::LabelSelector::parse(sel)
            .is_ok_and(|s| s.matches(&k9rs_filter::labels_of(obj))),
        RowFilter::Node(n) => str_at(obj, "/spec/nodeName") == Some(n),
        RowFilter::Selectors { labels, fields } => {
            (labels.is_empty() || row_matches(&RowFilter::Labels(labels.clone()), obj))
                && crate::jumps::fields_match(fields, obj)
        }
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
    fn each_kind_drills_into_its_own_children() {
        let n = json!({"metadata":{"name":"n1"}});
        let Some(Drill::Kind {
            filter, namespace, ..
        }) = drill(&Gvr::nodes(), &n)
        else {
            panic!("no drill from a node")
        };
        assert_eq!(filter, RowFilter::Node("n1".into()));
        assert!(namespace.is_none());
        assert!(row_matches(&filter, &json!({"spec":{"nodeName":"n1"}})));
        assert!(!row_matches(&filter, &json!({"spec":{"nodeName":"n2"}})));

        let pod = json!({"metadata":{"name":"p","namespace":"ns"}});
        assert_eq!(
            drill(&Gvr::pods(), &pod),
            Some(Drill::Containers {
                namespace: "ns".into(),
                name: "p".into()
            })
        );
        let svc = json!({"metadata":{"name":"s","namespace":"ns"},"spec":{"selector":{"app":"x"}}});
        assert!(matches!(drill(&Gvr::services(), &svc),
            Some(Drill::Kind { filter: RowFilter::Labels(s), .. }) if s == "app=x"));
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
        assert_eq!(drill(&Gvr::configmaps(), &cj), None);
    }
}
