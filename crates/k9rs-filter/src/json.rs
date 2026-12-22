//! Labels and selectors as they appear in Kubernetes JSON objects.

use std::collections::BTreeMap;

use serde_json::Value;

/// `metadata.labels` of `obj` (empty if absent; non-string values are skipped).
pub fn labels_of(obj: &Value) -> BTreeMap<String, String> {
    obj.pointer("/metadata/labels")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// `k=v,k2=v2`, sorted by key: a flat `map[string]string` as a selector string.
pub fn equality_selector<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_unstable();
    let parts: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
    parts.join(",")
}

/// The selector string (`app=web,tier in (a,b),!gone`) of a selector object:
/// either a `LabelSelector` (`matchLabels`/`matchExpressions`) or a flat
/// `map[string]string` (services).
///
/// `None` when it selects by nothing, or has a requirement that cannot be
/// expressed (missing `key` or unknown `operator`).
pub fn selector_string(selector: &Value) -> Option<String> {
    let map = selector.as_object()?;
    let labels = map.get("matchLabels");
    let expressions = map.get("matchExpressions");
    let out = if labels.is_none() && expressions.is_none() {
        let pairs = map
            .iter()
            .map(|(k, v)| Some((k.as_str(), v.as_str()?)))
            .collect::<Option<Vec<_>>>()?;
        equality_selector(pairs)
    } else {
        let mut parts = Vec::new();
        if let Some(m) = labels.and_then(Value::as_object) {
            let pairs = m
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str().unwrap_or("")));
            parts.push(equality_selector(pairs));
        }
        for e in expressions.and_then(Value::as_array).into_iter().flatten() {
            let key = e.get("key").and_then(Value::as_str)?;
            let values = e
                .get("values")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            parts.push(match e.get("operator").and_then(Value::as_str)? {
                "In" => format!("{key} in ({values})"),
                "NotIn" => format!("{key} notin ({values})"),
                "Exists" => key.to_owned(),
                "DoesNotExist" => format!("!{key}"),
                _ => return None,
            });
        }
        parts.retain(|p| !p.is_empty());
        parts.join(",")
    };
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LabelSelector;
    use serde_json::json;

    #[test]
    fn structured_and_flat_selectors() {
        let s = json!({"matchLabels": {"b": "2", "a": "1"}, "matchExpressions": [
            {"key": "t", "operator": "In", "values": ["x", "y"]},
            {"key": "n", "operator": "NotIn", "values": ["z"]},
            {"key": "k", "operator": "Exists"},
            {"key": "gone", "operator": "DoesNotExist"}]});
        let text = selector_string(&s).unwrap_or_default();
        assert_eq!(text, "a=1,b=2,t in (x,y),n notin (z),k,!gone");
        assert!(LabelSelector::parse(&text).is_ok());
        assert_eq!(
            selector_string(&json!({"b": "2", "a": "1"})).as_deref(),
            Some("a=1,b=2")
        );
    }

    #[test]
    fn nothing_to_select_by() {
        for s in [
            json!({}),
            json!({"matchLabels": {}}),
            json!({"a": 1}),
            json!("a=b"),
            json!({"matchExpressions": [{"key": "a", "operator": "Gt"}]}),
        ] {
            assert_eq!(selector_string(&s), None, "{s}");
        }
    }

    #[test]
    fn labels() {
        let o = json!({"metadata": {"labels": {"a": "1", "n": 2}}});
        assert_eq!(labels_of(&o), BTreeMap::from([("a".into(), "1".into())]));
        assert!(labels_of(&json!({})).is_empty());
    }
}
