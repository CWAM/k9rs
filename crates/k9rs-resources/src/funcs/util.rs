//! Small shared helpers for the function modules.
//!
//! Ported to Rust, with changes, from k9s (<https://github.com/derailed/k9s>, commit
//! 8aff312), `internal/render/helpers.go`.
//! Copyright Authors of K9s, Apache-2.0. See `NOTICE` in this crate.

use k9rs_core::{CellValue, Quantity};
use serde_json::Value;

/// k9s `MissingValue`.
pub(crate) const NONE: &str = "<none>";
/// k9s `NAValue`.
pub(crate) const NA: &str = "n/a";

pub(crate) fn str_at<'a>(v: &'a Value, ptr: &str) -> &'a str {
    k9rs_core::json::str_at(v, ptr).unwrap_or("")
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
    let pairs = m.and_then(Value::as_object).into_iter().flatten();
    k9rs_filter::equality_selector(pairs.map(|(k, v)| (k.as_str(), v.as_str().unwrap_or(""))))
}

/// A label selector object (structured or flat), rendered like `kubectl`.
pub(crate) fn selector_str(sel: &Value) -> String {
    k9rs_filter::selector_string(sel).unwrap_or_default()
}

/// `name:<ports>╱PROTO`: a port entry, omitting an empty name and TCP.
pub(crate) fn port_label(port: &Value, numbers: &str) -> String {
    let mut s = String::new();
    let name = field_str(port, "name");
    if !name.is_empty() {
        s.push_str(name);
        s.push(':');
    }
    s.push_str(numbers);
    let proto = field_str(port, "protocol");
    if !proto.is_empty() && proto != "TCP" {
        s.push('╱');
        s.push_str(proto);
    }
    s
}

/// The pod spec embedded in a controller (`template`), a CronJob, or a Pod itself.
pub(crate) fn pod_spec(obj: &Value) -> Option<&Value> {
    [
        "/spec/template/spec",
        "/spec/jobTemplate/spec/template/spec",
        "/template/spec",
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
    fn port_labels() {
        let udp = json!({"name": "dns", "protocol": "UDP"});
        assert_eq!(port_label(&udp, "53"), "dns:53╱UDP");
        assert_eq!(port_label(&json!({"protocol": "TCP"}), "80►0"), "80►0");
    }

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
