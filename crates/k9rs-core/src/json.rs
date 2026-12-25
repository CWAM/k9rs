//! Reading raw Kubernetes objects ([`serde_json::Value`]).

use serde_json::Value;

/// The string at JSON pointer `pointer`, if there is one.
#[must_use]
pub fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(Value::as_str)
}

/// `metadata.namespace`, `None` for cluster-scoped objects.
#[must_use]
pub fn namespace_of(obj: &Value) -> Option<&str> {
    str_at(obj, "/metadata/namespace")
}

/// The `(namespace, name)` identity of an object; `None` without a name.
#[must_use]
pub fn identity(obj: &Value) -> Option<(Option<String>, String)> {
    let name = str_at(obj, "/metadata/name")?.to_owned();
    Some((namespace_of(obj).map(str::to_owned), name))
}

/// Add the `apiVersion` and `kind` that listed and watched objects may lack.
/// Fields already present are kept; an empty argument adds nothing.
pub fn fill_type_meta(obj: &mut Value, api_version: &str, kind: &str) {
    if let Some(map) = obj.as_object_mut() {
        for (field, value) in [("apiVersion", api_version), ("kind", kind)] {
            if !value.is_empty() {
                map.entry(field).or_insert_with(|| value.into());
            }
        }
    }
}

/// An object as YAML, falling back to JSON for what YAML cannot express.
#[must_use]
pub fn to_yaml(v: &Value) -> String {
    serde_saphyr::to_string(v).unwrap_or_else(|_| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn identity_and_type_meta() {
        let mut o = json!({"kind": "Pod", "metadata": {"namespace": "a", "name": "p"}});
        assert_eq!(identity(&o), Some((Some("a".into()), "p".into())));
        assert_eq!(identity(&json!({"metadata": {}})), None);
        fill_type_meta(&mut o, "v1", "Other");
        assert_eq!(
            (&o["apiVersion"], &o["kind"]),
            (&json!("v1"), &json!("Pod"))
        );
        let mut bare = json!({});
        fill_type_meta(&mut bare, "", "");
        assert_eq!(bare, json!({}));
    }
}
