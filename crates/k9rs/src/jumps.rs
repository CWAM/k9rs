//! `jumps.yaml`: what Enter does on a kind, as configured by the user (k9s
//! custom jumps).

use std::collections::BTreeMap;

use k9rs_config::k9s::Jump;
use k9rs_resources::template::Template;
use serde_json::Value;

/// Where a jump leads, with its templates filled in from the source object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Resource to list (`group/version/resource`).
    pub resource: String,
    /// Namespace to list; `None` = all namespaces.
    pub namespace: Option<String>,
    /// Label selector (empty = none).
    pub labels: String,
    /// Field selector (empty = none).
    pub fields: String,
}

/// Apply `rule` to the selected object.
///
/// # Errors
/// A message naming the rule's part that cannot be filled in from `source`.
pub fn resolve(rule: &Jump, source: &Value) -> Result<Target, String> {
    if rule.target_gvr.is_empty() {
        return Err("targetGVR is required".into());
    }
    let labels = render(&rule.label_selector, source)?;
    if !labels.is_empty() {
        k9rs_filter::LabelSelector::parse(&labels)
            .map_err(|e| format!("invalid label selector {labels:?}: {e}"))?;
    }
    let own = source
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let namespace = match rule.target_namespace.as_str() {
        "" => own,
        "all" => None,
        other => Some(render(other, source)?).filter(|n| !n.is_empty()),
    };
    Ok(Target {
        resource: rule.target_gvr.clone(),
        namespace,
        labels,
        fields: render(&rule.field_selector, source)?,
    })
}

/// Fill in one of a rule's templates (see [`k9rs_resources::template`]).
fn render(template: &str, source: &Value) -> Result<String, String> {
    Template::parse(template)?.render(source)
}

/// What is wrong with the templates of `rules`, for `:warnings`.
pub fn check(rules: &BTreeMap<String, Jump>) -> Vec<String> {
    let mut problems = Vec::new();
    for (source, rule) in rules {
        for (field, template) in [
            ("labelSelector", &rule.label_selector),
            ("fieldSelector", &rule.field_selector),
            ("targetNamespace", &rule.target_namespace),
        ] {
            if let Err(e) = Template::parse(template) {
                problems.push(format!("{source}: {field}: {e}"));
            }
        }
    }
    problems
}

fn field<'a>(mut at: &'a Value, path: &str) -> Option<&'a Value> {
    for part in path.split('.').filter(|p| !p.is_empty()) {
        at = at.get(part)?;
    }
    Some(at)
}

/// Does `obj` pass the field selector `a.b=v,c!=w`?
pub fn fields_match(selector: &str, obj: &Value) -> bool {
    selector
        .split(',')
        .filter(|t| !t.trim().is_empty())
        .all(|term| {
            let (path, want, equal) = if let Some((p, v)) = term.split_once("!=") {
                (p, v, false)
            } else if let Some((p, v)) = term.split_once("==").or_else(|| term.split_once('=')) {
                (p, v, true)
            } else {
                return false;
            };
            let have = match field(obj, path.trim()) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(v) => v.to_string(),
            };
            (have == want.trim()) == equal
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_rules_k9s_ships_work() {
        // jumps/{certificates,karpenter,persistentvolumeclaims}.yaml of k9s.
        let src = json!({"metadata": {"name": "w", "namespace": "ns"},
            "spec": {"volumeName": "pv-1"}});
        for (labels, fields, namespace, want) in [
            (
                "",
                "metadata.name={{.metadata.name}}",
                "{{.metadata.namespace}}",
                ("", "metadata.name=w"),
            ),
            (
                "karpenter.sh/nodepool={{.metadata.name}}",
                "",
                "",
                ("karpenter.sh/nodepool=w", ""),
            ),
            (
                "",
                "metadata.name={{.spec.volumeName}}",
                "",
                ("", "metadata.name=pv-1"),
            ),
        ] {
            let rule = Jump {
                target_gvr: "v1/secrets".into(),
                label_selector: labels.into(),
                field_selector: fields.into(),
                target_namespace: namespace.into(),
            };
            let t = resolve(&rule, &src).expect("target");
            assert_eq!((t.labels.as_str(), t.fields.as_str()), want);
            assert_eq!(t.namespace.as_deref(), Some("ns"));
            let problems = check(&BTreeMap::from([("x".into(), rule)]));
            assert!(problems.is_empty(), "{problems:?}");
        }
    }

    #[test]
    fn unknown_functions_are_reported() {
        let rule = Jump {
            target_gvr: "v1/pods".into(),
            label_selector: "app={{ lower .metadata.name }}".into(),
            ..Jump::default()
        };
        let problems = check(&BTreeMap::from([("apps/v1/deployments".into(), rule)]));
        assert_eq!(
            problems,
            ["apps/v1/deployments: labelSelector: unknown function \"lower\""]
        );
    }

    #[test]
    fn templates_and_namespaces() {
        let src = json!({"metadata": {"name": "w", "namespace": "ns",
            "labels": {"app.io/name": "web"}}, "spec": {"replicas": 2}});
        let mut rule = Jump {
            target_gvr: "v1/pods".into(),
            label_selector: r#"app={{ index .metadata.labels "app.io/name" }}"#.into(),
            field_selector: "metadata.name={{.metadata.name}}".into(),
            target_namespace: String::new(),
        };
        let t = resolve(&rule, &src).expect("target");
        assert_eq!(t.labels, "app=web");
        assert_eq!(t.fields, "metadata.name=w");
        assert_eq!(t.namespace.as_deref(), Some("ns"));
        rule.target_namespace = "all".into();
        assert_eq!(resolve(&rule, &src).expect("target").namespace, None);
        rule.target_namespace = "{{.metadata.name}}-jobs".into();
        assert_eq!(
            resolve(&rule, &src).expect("target").namespace.as_deref(),
            Some("w-jobs")
        );
        rule.label_selector = "app={{.metadata.nope}}".into();
        assert!(resolve(&rule, &src).is_err());
        assert!(fields_match("metadata.name=w,spec.replicas!=3", &src));
        assert!(!fields_match("status.phase=Running", &src));
    }
}
