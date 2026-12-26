//! A descriptor from a `CustomResourceDefinition`'s `additionalPrinterColumns`:
//! the columns the server's `Table` of a custom resource has, computed from the
//! objects themselves, so that a watch can keep them current without listing
//! the `Table` again.

use k9rs_core::Gvr;
use serde_json::Value;

use crate::descriptor::{ColumnDef, ColumnType, Descriptor, When};

/// The columns the server shows for version `gvr.version` of `crd`: `NAME`,
/// the printer columns (`priority > 0` is wide) or `AGE` when there are none,
/// with an `AGE` column last, as k9s places it.
///
/// `None` if the definition does not serve that version or a column's
/// `jsonPath` is beyond [`crate::jsonpath`]; the server's `Table` is needed then.
#[must_use]
pub fn descriptor_from_crd(gvr: &Gvr, namespaced: bool, crd: &Value) -> Option<Descriptor> {
    let version = crd
        .pointer("/spec/versions")?
        .as_array()?
        .iter()
        .find(|v| v["name"].as_str() == Some(gvr.version.as_str()))?;
    let printed = version["additionalPrinterColumns"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();

    let mut columns = Vec::with_capacity(printed.len() + 3);
    if namespaced {
        columns.push(ColumnDef {
            when: Some(When::AllNamespaces),
            ..path_column("NAMESPACE", ".metadata.namespace", ColumnType::Text)
        });
    }
    columns.push(path_column("NAME", ".metadata.name", ColumnType::Text));
    let mut age = None;
    for c in printed {
        let name = c["name"].as_str()?.to_uppercase();
        let ty = match c["type"].as_str() {
            Some("integer") => ColumnType::Int,
            Some("date") => ColumnType::Age,
            _ => ColumnType::Text,
        };
        let column = ColumnDef {
            wide: c["priority"].as_i64().unwrap_or(0) > 0,
            ..path_column(&name, c["jsonPath"].as_str()?, ty)
        };
        if name == "AGE" && age.is_none() {
            age = Some(column);
        } else {
            columns.push(column);
        }
    }
    if printed.is_empty() {
        age = Some(path_column(
            "AGE",
            ".metadata.creationTimestamp",
            ColumnType::Age,
        ));
    }
    columns.extend(age);
    let mut desc = Descriptor::new(gvr.clone(), namespaced, columns);
    desc.prepare().ok()?;
    Some(desc)
}

/// A column showing the first value at `path`, as the server does.
fn path_column(name: &str, path: &str, ty: ColumnType) -> ColumnDef {
    ColumnDef {
        name: name.to_owned(),
        path: Some(path.to_owned()),
        first: true,
        ty,
        ..ColumnDef::default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::RenderCtx;

    fn crd(columns: &Value) -> Value {
        json!({"spec": {"versions": [
            {"name": "v1alpha1"},
            {"name": "v1", "additionalPrinterColumns": columns},
        ]}})
    }

    fn render(desc: &Descriptor, obj: &Value) -> Vec<(String, String, bool)> {
        let rc = RenderCtx {
            all_namespaces: false,
            metrics: None,
        };
        let row = desc.render(obj, &rc).expect("row");
        desc.column_specs(false)
            .into_iter()
            .zip(row.cells)
            .map(|(c, v)| (c.name, v.display(k9rs_core::Timestamp::now()), c.wide))
            .collect()
    }

    #[test]
    fn columns_follow_the_definition_with_age_last() {
        let gvr = Gvr::new("example.com", "v1", "widgets");
        let crd = crd(&json!([
            {"name": "Age", "type": "date", "jsonPath": ".metadata.creationTimestamp"},
            {"name": "Ready", "type": "string",
             "jsonPath": ".status.conditions[?(@.type==\"Ready\")].status"},
            {"name": "Size", "type": "integer", "jsonPath": ".spec.size", "priority": 1},
            {"name": "Host", "type": "string", "jsonPath": ".spec.hosts[*]"},
            {"name": "Paused", "type": "boolean", "jsonPath": ".spec.paused"},
        ]));
        let desc = descriptor_from_crd(&gvr, true, &crd).expect("descriptor");
        let obj = json!({"metadata": {"name": "w", "namespace": "n"},
            "spec": {"size": 3, "hosts": ["a.test", "b.test"]},
            "status": {"conditions": [{"type": "Other", "status": "False"},
                                      {"type": "Ready", "status": "True"}]}});
        let got = render(&desc, &obj);
        let names: Vec<_> = got.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, ["NAME", "READY", "SIZE", "HOST", "PAUSED", "AGE"]);
        assert_eq!(got[1].1, "True");
        assert_eq!((got[2].1.as_str(), got[2].2), ("3", true));
        assert_eq!(got[3].1, "a.test");
        assert_eq!(got[4].1, render_missing());
        assert_eq!(desc.column_specs(true)[0].name, "NAMESPACE");
    }

    fn render_missing() -> String {
        k9rs_core::CellValue::Missing.display(k9rs_core::Timestamp::now())
    }

    #[test]
    fn without_printer_columns_there_is_name_and_age() {
        let gvr = Gvr::new("example.com", "v1alpha1", "widgets");
        let desc = descriptor_from_crd(&gvr, false, &crd(&json!([]))).expect("descriptor");
        let names: Vec<_> = desc
            .column_specs(true)
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, ["NAME", "AGE"]);
    }

    #[test]
    fn an_unknown_version_or_path_is_left_to_the_server() {
        let gvr = Gvr::new("example.com", "v2", "widgets");
        assert!(descriptor_from_crd(&gvr, true, &crd(&json!([]))).is_none());
        let gvr = Gvr::new("example.com", "v1", "widgets");
        let odd = crd(&json!([{"name": "X", "type": "string", "jsonPath": "..deep"}]));
        assert!(descriptor_from_crd(&gvr, true, &odd).is_none());
    }
}
