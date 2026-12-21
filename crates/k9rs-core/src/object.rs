//! Identity of a single Kubernetes object.

use std::fmt;

use crate::gvr::Gvr;

/// Uniquely identifies an object within a cluster session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectKey {
    /// The resource type.
    pub gvr: Gvr,
    /// Namespace, `None` for cluster-scoped objects.
    pub namespace: Option<String>,
    /// Object name.
    pub name: String,
}

impl ObjectKey {
    /// Build a key.
    pub fn new(gvr: Gvr, namespace: Option<String>, name: impl Into<String>) -> Self {
        Self {
            gvr,
            namespace,
            name: name.into(),
        }
    }

    /// Extract the key of a raw object (`metadata.namespace` / `metadata.name`).
    /// Returns `None` if the object has no name.
    pub fn from_value(gvr: &Gvr, obj: &serde_json::Value) -> Option<Self> {
        let meta = obj.get("metadata")?;
        let name = meta.get("name")?.as_str()?.to_owned();
        let namespace = meta
            .get("namespace")
            .and_then(|n| n.as_str())
            .map(str::to_owned);
        Some(Self {
            gvr: gvr.clone(),
            namespace,
            name,
        })
    }
}

impl fmt::Display for ObjectKey {
    /// `namespace/name`, or just `name` when cluster-scoped.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.namespace {
            Some(ns) => write!(f, "{ns}/{}", self.name),
            None => f.write_str(&self.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn from_value_and_display() {
        let gvr = Gvr::core("v1", "pods");
        let k =
            ObjectKey::from_value(&gvr, &json!({"metadata":{"name":"a","namespace":"b"}})).unwrap();
        assert_eq!(k.to_string(), "b/a");
        let n = ObjectKey::from_value(&gvr, &json!({"metadata":{"name":"node1"}})).unwrap();
        assert_eq!(n.to_string(), "node1");
        assert!(ObjectKey::from_value(&gvr, &json!({})).is_none());
    }
}
