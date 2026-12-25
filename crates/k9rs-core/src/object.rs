//! Identity of a single Kubernetes object.

use std::fmt;
use std::sync::Arc;

use crate::gvr::Gvr;

/// Uniquely identifies an object within a cluster session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectKey {
    /// The resource type. Shared: a table holds one key per row, and they all
    /// name the same few resources.
    pub gvr: Arc<Gvr>,
    /// Namespace, `None` for cluster-scoped objects.
    pub namespace: Option<String>,
    /// Object name.
    pub name: String,
}

impl ObjectKey {
    /// Build a key.
    pub fn new(
        gvr: impl Into<Arc<Gvr>>,
        namespace: Option<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            gvr: gvr.into(),
            namespace,
            name: name.into(),
        }
    }

    /// Extract the key of a raw object (`metadata.namespace` / `metadata.name`).
    /// Returns `None` if the object has no name.
    pub fn from_value(gvr: &Arc<Gvr>, obj: &serde_json::Value) -> Option<Self> {
        let meta = obj.get("metadata")?;
        let name = meta.get("name")?.as_str()?.to_owned();
        let namespace = meta
            .get("namespace")
            .and_then(|n| n.as_str())
            .map(str::to_owned);
        Some(Self {
            gvr: Arc::clone(gvr),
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

/// An object as a watch store keeps it: compact JSON text, parsed on demand.
///
/// A parsed [`serde_json::Value`] takes about twelve times the memory of the
/// text it came from, and a cluster has many more objects than are looked at
/// at any one time.
#[derive(Clone, PartialEq, Eq)]
pub struct PackedObject {
    namespace: Option<Box<str>>,
    name: Box<str>,
    json: Box<[u8]>,
}

impl PackedObject {
    /// Pack `obj`. Returns `None` if it has no `metadata.name`.
    pub fn new(obj: &serde_json::Value) -> Option<Self> {
        let meta = obj.get("metadata")?;
        Some(Self {
            name: meta.get("name")?.as_str()?.into(),
            namespace: meta
                .get("namespace")
                .and_then(serde_json::Value::as_str)
                .map(Box::from),
            json: serde_json::to_vec(obj).ok()?.into_boxed_slice(),
        })
    }

    /// `metadata.namespace`, `None` for cluster-scoped objects.
    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    /// `metadata.name`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Parse the object. Every call builds a new value: keep it for as long as
    /// it is needed, and no longer.
    pub fn value(&self) -> serde_json::Value {
        // The bytes are our own serialisation of a `Value`, so this cannot
        // fail for anything the API server's decoder accepted.
        serde_json::from_slice(&self.json).unwrap_or_default()
    }
}

impl fmt::Debug for PackedObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.json))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn packed_objects_round_trip() {
        let obj = json!({"apiVersion": "v1", "metadata": {"name": "a", "namespace": "b",
            "managedFields": [{"manager": "m"}]}, "spec": {"n": 1, "f": 1.5, "s": "é\n"}});
        let packed = PackedObject::new(&obj).unwrap();
        assert_eq!((packed.namespace(), packed.name()), (Some("b"), "a"));
        assert_eq!(packed.value(), obj);
        assert!(PackedObject::new(&json!({"metadata": {}})).is_none());
    }

    #[test]
    fn from_value_and_display() {
        let gvr = Arc::new(Gvr::core("v1", "pods"));
        let k =
            ObjectKey::from_value(&gvr, &json!({"metadata":{"name":"a","namespace":"b"}})).unwrap();
        assert_eq!(k.to_string(), "b/a");
        let n = ObjectKey::from_value(&gvr, &json!({"metadata":{"name":"node1"}})).unwrap();
        assert_eq!(n.to_string(), "node1");
        assert!(ObjectKey::from_value(&gvr, &json!({})).is_none());
    }
}
