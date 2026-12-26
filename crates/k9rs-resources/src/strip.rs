//! What is left out when an object is shown to a person.

use serde_json::Value;

/// Remove `metadata.managedFields`, the server-side apply bookkeeping.
pub fn strip_managed_fields(obj: &mut Value) {
    if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
}
