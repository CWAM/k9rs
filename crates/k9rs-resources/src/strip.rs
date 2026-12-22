//! What is left out when an object is shown to a person.

use serde_json::Value;

/// Remove `metadata.managedFields`, the server-side apply bookkeeping.
pub fn strip_managed_fields(obj: &mut Value) {
    if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_managed_fields_go() {
        let mut o = json!({"metadata": {"name": "a", "managedFields": [1]}, "status": {}});
        strip_managed_fields(&mut o);
        assert_eq!(o, json!({"metadata": {"name": "a"}, "status": {}}));
        let mut other = json!([1]);
        strip_managed_fields(&mut other);
        assert_eq!(other, json!([1]));
    }
}
