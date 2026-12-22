//! `jumps.yaml`: what Enter does on a kind, as configured by the user (k9s
//! custom jumps).

use k9rs_config::k9s::Jump;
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

/// The subset of Go templates jump rules use: `{{ .a.b }}` and
/// `{{ index .a.b "key.with/dots" }}`.
fn render(template: &str, source: &Value) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let (before, after) = rest.split_at(start);
        let end = after
            .find("}}")
            .ok_or_else(|| format!("unclosed {{{{ in {template:?}"))?;
        let mut expr = &after[2..end];
        let mut tail = &after[end + 2..];
        let mut before = before;
        if let Some(e) = expr.strip_prefix('-') {
            expr = e;
            before = before.trim_end();
        }
        if let Some(e) = expr.strip_suffix('-') {
            expr = e;
            tail = tail.trim_start();
        }
        out.push_str(before);
        out.push_str(&eval(expr.trim(), source)?);
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}

fn field<'a>(mut at: &'a Value, path: &str) -> Option<&'a Value> {
    for part in path.split('.').filter(|p| !p.is_empty()) {
        at = at.get(part)?;
    }
    Some(at)
}

fn eval(expr: &str, source: &Value) -> Result<String, String> {
    let unsupported = || format!("unsupported template expression {expr:?}");
    let found = if let Some(args) = expr.strip_prefix("index ") {
        let mut words = args.split_whitespace();
        let base = words.next().filter(|w| w.starts_with('.'));
        let mut at = field(source, base.ok_or_else(unsupported)?);
        for word in words {
            let key = word.trim_matches('"');
            at = at.and_then(|v| match key.parse::<usize>() {
                Ok(i) if v.is_array() => v.get(i),
                _ => v.get(key),
            });
        }
        at
    } else if expr.starts_with('.') && !expr.contains(char::is_whitespace) {
        field(source, expr)
    } else {
        return Err(unsupported());
    };
    match found {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(v @ (Value::Number(_) | Value::Bool(_))) => Ok(v.to_string()),
        _ => Err(format!("the object has no value for {expr}")),
    }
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
