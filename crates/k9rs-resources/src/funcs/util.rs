//! Small shared helpers for the function modules (k9s `render/helpers.go`).

use k9rs_core::{CellValue, Quantity};
use serde_json::Value;

/// k9s `MissingValue`.
pub(crate) const NONE: &str = "<none>";
/// k9s `NAValue`.
pub(crate) const NA: &str = "n/a";

pub(crate) fn str_at<'a>(v: &'a Value, ptr: &str) -> &'a str {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn i64_at(v: &Value, ptr: &str) -> i64 {
    v.pointer(ptr).and_then(Value::as_i64).unwrap_or(0)
}

pub(crate) fn bool_at(v: &Value, ptr: &str) -> bool {
    v.pointer(ptr).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn arr_at<'a>(v: &'a Value, ptr: &str) -> &'a [Value] {
    v.pointer(ptr)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

pub(crate) fn field_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn text(s: impl Into<String>) -> CellValue {
    CellValue::Text(s.into())
}

/// Text, or `n/a` when empty (k9s `na`).
pub(crate) fn na(s: &str) -> String {
    if s.is_empty() {
        NA.to_owned()
    } else {
        s.to_owned()
    }
}

/// `k=v,k=v` sorted by key (k9s `mapToStr`).
pub(crate) fn map_to_str(m: Option<&Value>) -> String {
    let Some(obj) = m.and_then(Value::as_object) else {
        return String::new();
    };
    let mut kv: Vec<(&str, &str)> = obj
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str().unwrap_or("")))
        .collect();
    kv.sort_unstable();
    let mut out = String::new();
    for (i, (k, v)) in kv.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    out
}

/// A Kubernetes label selector (`matchLabels`/`matchExpressions`) or a flat
/// `map[string]string` selector, rendered like `kubectl`.
pub(crate) fn selector_str(sel: &Value) -> String {
    let has_structured = sel.get("matchLabels").is_some() || sel.get("matchExpressions").is_some();
    if !has_structured {
        return map_to_str(Some(sel));
    }
    let mut parts: Vec<String> = Vec::new();
    let ml = map_to_str(sel.get("matchLabels"));
    if !ml.is_empty() {
        parts.extend(ml.split(',').map(str::to_owned));
    }
    for e in arr_at(sel, "/matchExpressions") {
        let key = field_str(e, "key");
        let vals: Vec<&str> = e
            .get("values")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        parts.push(match field_str(e, "operator") {
            "In" => format!("{key} in ({})", vals.join(",")),
            "NotIn" => format!("{key} notin ({})", vals.join(",")),
            "Exists" => key.to_owned(),
            "DoesNotExist" => format!("!{key}"),
            op => format!("{key} {op}"),
        });
    }
    parts.join(",")
}

/// The pod spec embedded in a controller (`template`), a CronJob, or a Pod itself.
pub(crate) fn pod_spec(obj: &Value) -> Option<&Value> {
    [
        "/spec/template/spec",
        "/spec/jobTemplate/spec/template/spec",
        "/spec",
    ]
    .iter()
    .find_map(|p| obj.pointer(p).filter(|s| s.get("containers").is_some()))
}

/// Container names or images (init containers first) from the pod spec.
pub(crate) fn container_field(obj: &Value, key: &str) -> Vec<String> {
    let Some(spec) = pod_spec(obj) else {
        return Vec::new();
    };
    ["initContainers", "containers"]
        .iter()
        .flat_map(|k| arr_at(spec, &format!("/{k}")).iter())
        .map(|c| field_str(c, key).to_owned())
        .collect()
}

/// Quantity string at `ptr`, zero when absent or malformed.
pub(crate) fn qty_at(v: &Value, ptr: &str) -> Quantity {
    v.pointer(ptr)
        .and_then(Value::as_str)
        .and_then(|s| Quantity::parse(s).ok())
        .unwrap_or_default()
}

/// `true` when the object has a `metadata.deletionTimestamp`.
pub(crate) fn is_deleting(obj: &Value) -> bool {
    obj.pointer("/metadata/deletionTimestamp")
        .is_some_and(|v| !v.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selectors() {
        assert_eq!(map_to_str(Some(&json!({"b":"2","a":"1"}))), "a=1,b=2");
        let s = json!({"matchLabels":{"app":"x"},"matchExpressions":[
            {"key":"tier","operator":"In","values":["a","b"]},
            {"key":"gone","operator":"DoesNotExist"}]});
        assert_eq!(selector_str(&s), "app=x,tier in (a,b),!gone");
        assert_eq!(selector_str(&json!({"app":"x"})), "app=x");
    }
}
