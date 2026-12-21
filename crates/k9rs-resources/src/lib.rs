//! Descriptor-driven resource rendering (ADR-0002). **No kube dependency**:
//! objects arrive as [`serde_json::Value`].
//!
//! Adding a kind = one [`Descriptor`] entry in [`Registry::builtin`].

use std::collections::BTreeMap;

use k9rs_core::{CellValue, ColumnSpec, Gvr, Health, ObjectKey, Row};
use serde_json::Value;

/// Declarative description of how to present one resource kind.
#[derive(Debug, Clone)]
pub struct Descriptor {
    /// The resource.
    pub gvr: Gvr,
    /// Whether objects are namespaced.
    pub namespaced: bool,
    /// Columns, in display order. `NAME` (and `NAMESPACE`) come first.
    pub columns: Vec<ColumnSpec>,
}

impl Descriptor {
    /// Build a [`Row`] from a raw object, or `None` if it has no name.
    pub fn render(&self, obj: &Value) -> Option<Row> {
        let key = ObjectKey::from_value(&self.gvr, obj)?;
        let mut cells = Vec::with_capacity(self.columns.len());
        for col in &self.columns {
            cells.push(match col.name.as_str() {
                "NAMESPACE" => key
                    .namespace
                    .clone()
                    .map_or(CellValue::Missing, CellValue::Text),
                "NAME" => CellValue::Text(key.name.clone()),
                _ => CellValue::Missing,
            });
        }
        Some(Row {
            key,
            cells,
            health: Health::Unknown,
            labels: labels(obj),
        })
    }
}

fn labels(obj: &Value) -> BTreeMap<String, String> {
    obj.pointer("/metadata/labels")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Registry of descriptors, keyed by [`Gvr`].
#[derive(Debug, Default)]
pub struct Registry {
    by_gvr: BTreeMap<Gvr, Descriptor>,
}

impl Registry {
    /// The built-in descriptors (Phase 0: pods only).
    pub fn builtin() -> Self {
        let mut r = Self::default();
        r.insert(Descriptor {
            gvr: Gvr::core("v1", "pods"),
            namespaced: true,
            columns: vec![ColumnSpec::text("NAMESPACE"), ColumnSpec::text("NAME")],
        });
        r
    }

    /// Add or replace a descriptor.
    pub fn insert(&mut self, d: Descriptor) {
        self.by_gvr.insert(d.gvr.clone(), d);
    }

    /// Look up a descriptor.
    pub fn get(&self, gvr: &Gvr) -> Option<&Descriptor> {
        self.by_gvr.get(gvr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_pod_row() {
        let reg = Registry::builtin();
        let d = reg.get(&Gvr::core("v1", "pods")).unwrap();
        let row = d
            .render(&json!({"metadata":{"name":"a","namespace":"ns","labels":{"app":"x"}}}))
            .unwrap();
        assert_eq!(
            row.cells,
            vec![CellValue::Text("ns".into()), CellValue::Text("a".into())]
        );
        assert_eq!(row.labels["app"], "x");
        assert!(d.render(&json!({})).is_none());
    }
}
