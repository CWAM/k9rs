//! The metadata shared by all describers, and the describer for kinds without
//! one of their own.

use serde_json::Value;

use super::Cx;
use super::writer::*;
use crate::diff::LAST_APPLIED_ANNOTATION;

/// `Name:` and, for namespaced objects, `Namespace:`.
pub(super) fn name(cx: &Cx<'_>, out: &mut Out) {
    out.field(0, "Name", str_at(cx.obj, "/metadata/name"));
    out.opt(0, "Namespace", str_at(cx.obj, "/metadata/namespace"));
}

pub(super) fn labels(cx: &Cx<'_>, out: &mut Out) {
    out.map(0, "Labels", cx.obj.pointer("/metadata/labels"), "=");
}

/// Annotations, without the last-applied copy of the manifest (as `kubectl`;
/// for a Secret it repeats the values).
pub(super) fn annotations(level: usize, meta: Option<&Value>, out: &mut Out) {
    let items: Vec<String> = sorted(meta.and_then(|m| m.get("annotations")))
        .into_iter()
        .filter(|(k, _)| *k != LAST_APPLIED_ANNOTATION)
        .map(|(k, v)| format!("{k}: {}", scalar(v)))
        .collect();
    out.list(level, "Annotations", &items);
}

/// Name, namespace, labels and annotations.
pub(super) fn head(cx: &Cx<'_>, out: &mut Out) {
    name(cx, out);
    labels(cx, out);
    annotations(0, cx.obj.get("metadata"), out);
}

/// `Kind/name` of the controlling owner.
pub(super) fn controlled_by(cx: &Cx<'_>, out: &mut Out) {
    let owner = arr_at(cx.obj, "/metadata/ownerReferences")
        .iter()
        .find(|o| bool_at(o, "/controller"));
    if let Some(o) = owner {
        let by = format!("{}/{}", field_str(o, "kind"), field_str(o, "name"));
        out.field(0, "Controlled By", by);
    }
}

/// Nested keys, indented, as `kubectl`'s generic describer writes them.
pub(super) fn tree(level: usize, key: &str, value: &Value, out: &mut Out) {
    let key = label(key);
    match value {
        Value::Object(map) if !map.is_empty() => {
            out.header(level, &format!("{key}:"));
            entries(level + 1, value, out);
        }
        Value::Array(items) if !items.is_empty() => {
            if items.iter().any(|i| i.is_object() || i.is_array()) {
                out.header(level, &format!("{key}:"));
                for item in items {
                    if item.is_object() {
                        entries(level + 1, item, out);
                    } else {
                        out.header(level + 1, &scalar(item));
                    }
                }
            } else {
                let items: Vec<String> = items.iter().map(scalar).collect();
                out.list(level, &key, &items);
            }
        }
        Value::Object(_) | Value::Array(_) | Value::Null => out.field(level, &key, NONE),
        Value::String(s) if s.trim_end().contains('\n') => {
            out.header(level, &format!("{key}:"));
            out.raw(s);
        }
        other => out.field(level, &key, scalar(other)),
    }
}

fn entries(level: usize, object: &Value, out: &mut Out) {
    for (k, v) in sorted(Some(object)) {
        tree(level, k, v, out);
    }
}

pub(super) fn generic(cx: &Cx<'_>, out: &mut Out) {
    out.field(0, "Name", str_at(cx.obj, "/metadata/name"));
    out.field(0, "Namespace", str_at(cx.obj, "/metadata/namespace"));
    labels(cx, out);
    annotations(0, cx.obj.get("metadata"), out);
    out.opt(0, "API Version", str_at(cx.obj, "/apiVersion"));
    out.opt(0, "Kind", str_at(cx.obj, "/kind"));
    out.header(0, "Metadata:");
    for (k, v) in sorted(cx.obj.get("metadata")) {
        let shown = [
            "name",
            "namespace",
            "labels",
            "annotations",
            "managedFields",
        ];
        if !shown.contains(&k.as_str()) {
            tree(1, k, v, out);
        }
    }
    // spec first, then whatever else the kind has, then status.
    let top = ["apiVersion", "kind", "metadata", "status"];
    for (k, v) in sorted(Some(cx.obj)) {
        if !top.contains(&k.as_str()) {
            tree(0, k, v, out);
        }
    }
    if let Some(status) = cx.obj.get("status") {
        tree(0, "status", status, out);
    }
}
