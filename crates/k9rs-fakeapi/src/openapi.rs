//! `/openapi/v3`: a small document for core and `apps`, and one per CRD group
//! version made from the stored definitions, as a real API server does.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::{Map, Value, json};

use crate::store::Store;

/// The built-in documents, by index key.
const BUILTIN: &[(&str, &str)] = &[
    ("api/v1", include_str!("../fixtures/openapi/api_v1.json")),
    (
        "apis/apps/v1",
        include_str!("../fixtures/openapi/apis_apps_v1.json"),
    ),
];

/// A CRD version's schema as a component, with the parts the server adds.
fn component(crd: &Value, version: &Value) -> Option<(String, Value)> {
    let spec = crd.get("spec")?;
    let group = spec.get("group")?.as_str()?;
    let kind = spec.pointer("/names/kind")?.as_str()?;
    let name = version.get("name")?.as_str()?;
    let mut schema = version.pointer("/schema/openAPIV3Schema")?.clone();
    let properties = schema
        .as_object_mut()?
        .entry("properties")
        .or_insert_with(|| Value::Object(Map::new()));
    for field in ["apiVersion", "kind"] {
        properties[field] = json!({"type": "string"});
    }
    properties["metadata"] =
        json!({"type": "object", "description": "Standard object's metadata."});
    schema["x-kubernetes-group-version-kind"] =
        json!([{"group": group, "version": name, "kind": kind}]);
    let reversed: Vec<&str> = group.rsplit('.').collect();
    Some((format!("{}.{name}.{kind}", reversed.join(".")), schema))
}

fn documents(store: &Store) -> Vec<(String, Value)> {
    let mut all: Vec<(String, Value)> = BUILTIN
        .iter()
        .filter_map(|(key, text)| Some(((*key).to_owned(), serde_json::from_str(text).ok()?)))
        .collect();
    let (_, crds) = store.list("apiextensions.k8s.io", "customresourcedefinitions", None);
    for crd in &crds {
        let Some(group) = crd.pointer("/spec/group").and_then(Value::as_str) else {
            continue;
        };
        let versions = crd.pointer("/spec/versions").and_then(Value::as_array);
        for version in versions.into_iter().flatten() {
            let Some((name, schema)) = component(crd, version) else {
                continue;
            };
            let key = format!(
                "apis/{group}/{}",
                version["name"].as_str().unwrap_or_default()
            );
            if !all.iter().any(|(k, _)| *k == key) {
                all.push((
                    key.clone(),
                    json!({"openapi": "3.0.0", "components": {"schemas": {}}}),
                ));
            }
            if let Some((_, doc)) = all.iter_mut().find(|(k, _)| *k == key) {
                doc["components"]["schemas"][name] = schema;
            }
        }
    }
    all
}

/// The index: every document's URL, with a hash of its content.
pub(crate) fn index(store: &Store) -> Value {
    let paths: Map<String, Value> = documents(store)
        .into_iter()
        .map(|(key, doc)| {
            let mut hash = DefaultHasher::new();
            doc.to_string().hash(&mut hash);
            let url = format!("/openapi/v3/{key}?hash={:016X}", hash.finish());
            (key, json!({"serverRelativeURL": url}))
        })
        .collect();
    json!({"paths": paths})
}

/// The document at `key` (`api/v1`, `apis/<group>/<version>`).
pub(crate) fn document(store: &Store, key: &str) -> Option<Value> {
    documents(store)
        .into_iter()
        .find_map(|(k, doc)| (k == key).then_some(doc))
}
