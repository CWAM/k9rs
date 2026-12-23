//! Namespaces, config maps, secrets and service accounts.

use serde_json::Value;

use super::Cx;
use super::generic::{head, name};
use super::writer::*;

pub(super) fn namespace(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    head(cx, out);
    out.field(0, "Status", str_at(o, "/status/phase"));
    out.blank();
    if cx.related.quotas.is_empty() {
        out.header(0, "No resource quota.");
    } else {
        out.header(0, "Resource Quotas");
        for q in &cx.related.quotas {
            out.field(1, "Name", str_at(q, "/metadata/name"));
            let rows: Vec<Vec<String>> = sorted(q.pointer("/status/hard"))
                .into_iter()
                .map(|(k, hard)| {
                    let used = q
                        .pointer("/status/used")
                        .and_then(|u| u.get(k))
                        .map_or_else(String::new, scalar);
                    vec![k.clone(), used, scalar(hard)]
                })
                .collect();
            out.table(1, &["Resource", "Used", "Hard"], &rows);
        }
    }
    out.blank();
    if cx.related.limit_ranges.is_empty() {
        out.header(0, "No LimitRange resource.");
        return;
    }
    let mut rows = Vec::new();
    for range in &cx.related.limit_ranges {
        for limit in arr_at(range, "/spec/limits") {
            let columns = [
                "min",
                "max",
                "defaultRequest",
                "default",
                "maxLimitRequestRatio",
            ];
            let mut resources: Vec<&String> = columns
                .iter()
                .flat_map(|c| sorted(limit.get(*c)))
                .map(|(k, _)| k)
                .collect();
            resources.sort();
            resources.dedup();
            for resource in resources {
                let mut row = vec![field_str(limit, "type").to_owned(), resource.clone()];
                row.extend(columns.iter().map(|c| {
                    limit
                        .get(*c)
                        .and_then(|m| m.get(resource))
                        .map_or_else(|| "-".to_owned(), scalar)
                }));
                rows.push(row);
            }
        }
    }
    out.header(0, "Resource Limits");
    out.table(
        1,
        &[
            "Type",
            "Resource",
            "Min",
            "Max",
            "Default Request",
            "Default Limit",
            "Max Limit/Request Ratio",
        ],
        &rows,
    );
}

/// The decoded length of a base64 string.
fn decoded_len(b64: &str) -> usize {
    let chars = b64
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=');
    chars.count() * 3 / 4
}

pub(super) fn config_map(cx: &Cx<'_>, out: &mut Out) {
    head(cx, out);
    out.blank();
    out.header(0, "Data");
    out.header(0, "====");
    for (k, v) in sorted(cx.obj.get("data")) {
        let value = scalar(v);
        out.header(0, &format!("{k}: ({} bytes)", value.len()));
        out.header(0, "----");
        out.raw(&value);
        out.blank();
    }
    out.blank();
    out.header(0, "BinaryData");
    out.header(0, "====");
    for (k, v) in sorted(cx.obj.get("binaryData")) {
        out.field(0, k, format!("{} bytes", decoded_len(&scalar(v))));
    }
}

/// Keys and sizes only: a value is never written.
pub(super) fn secret(cx: &Cx<'_>, out: &mut Out) {
    head(cx, out);
    out.blank();
    out.field(0, "Type", or(cx.obj, "/type", "Opaque"));
    out.blank();
    out.header(0, "Data");
    out.header(0, "====");
    for (k, v) in sorted(cx.obj.get("data")) {
        let size = v.as_str().map_or(0, decoded_len);
        out.field(0, k, format!("{size} bytes"));
    }
    // Write-only in the API, so only seen on manifests that were never stored.
    for (k, v) in sorted(cx.obj.get("stringData")) {
        let size = v.as_str().map_or(0, str::len);
        out.field(0, k, format!("{size} bytes"));
    }
}

pub(super) fn service_account(cx: &Cx<'_>, out: &mut Out) {
    name(cx, out);
    super::generic::labels(cx, out);
    super::generic::annotations(0, cx.obj.get("metadata"), out);
    let names = |ptr: &str| -> Vec<String> {
        arr_at(cx.obj, ptr)
            .iter()
            .map(|r: &Value| field_str(r, "name").to_owned())
            .collect()
    };
    out.list(0, "Image pull secrets", &names("/imagePullSecrets"));
    out.list(0, "Mountable secrets", &names("/secrets"));
    if let Some(mount) = at(cx.obj, "/automountServiceAccountToken") {
        out.field(0, "Automount token", mount);
    }
}
