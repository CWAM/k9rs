//! Roles and role bindings.

use super::Cx;
use super::generic::head;
use super::writer::*;

pub(super) fn role(cx: &Cx<'_>, out: &mut Out) {
    head(cx, out);
    let mut rows = Vec::new();
    for rule in arr_at(cx.obj, "/rules") {
        let names = format!("[{}]", joined(rule, "/resourceNames", " "));
        let verbs = format!("[{}]", joined(rule, "/verbs", " "));
        for group in arr_at(rule, "/apiGroups").iter().map(scalar) {
            for resource in arr_at(rule, "/resources").iter().map(scalar) {
                // `pods/log` of group `x` is written `pods.x/log`.
                let (kind, sub) = match resource.split_once('/') {
                    Some((kind, sub)) => (kind, format!("/{sub}")),
                    None => (resource.as_str(), String::new()),
                };
                let dot = if group.is_empty() { "" } else { "." };
                rows.push(vec![
                    format!("{kind}{dot}{group}{sub}"),
                    "[]".to_owned(),
                    names.clone(),
                    verbs.clone(),
                ]);
            }
        }
        for url in arr_at(rule, "/nonResourceURLs").iter().map(scalar) {
            rows.push(vec![
                String::new(),
                format!("[{url}]"),
                names.clone(),
                verbs.clone(),
            ]);
        }
    }
    rows.sort();
    out.header(0, "PolicyRule:");
    out.table(
        1,
        &["Resources", "Non-Resource URLs", "Resource Names", "Verbs"],
        &rows,
    );
}

pub(super) fn binding(cx: &Cx<'_>, out: &mut Out) {
    head(cx, out);
    out.header(0, "Role:");
    out.field(1, "Kind", str_at(cx.obj, "/roleRef/kind"));
    out.field(1, "Name", str_at(cx.obj, "/roleRef/name"));
    let rows: Vec<Vec<String>> = arr_at(cx.obj, "/subjects")
        .iter()
        .map(|s| {
            ["kind", "name", "namespace"]
                .iter()
                .map(|f| field_str(s, f).to_owned())
                .collect()
        })
        .collect();
    out.header(0, "Subjects:");
    out.table(1, &["Kind", "Name", "Namespace"], &rows);
}
