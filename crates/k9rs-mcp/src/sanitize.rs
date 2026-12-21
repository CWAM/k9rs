//! What is removed from objects before they leave the server.

use k9rs_core::Gvr;
use k9rs_resources::diff::LAST_APPLIED_ANNOTATION;
use serde_json::Value;

/// Strip `managedFields` and, unless `reveal`, redact Secret payloads.
///
/// An object counts as a Secret if it was fetched as `v1/secrets` (list items
/// carry no `kind`) or says it is one. The last-applied annotation of a Secret
/// repeats its data, so it is removed too.
pub(crate) fn sanitize(obj: &mut Value, gvr: &Gvr, reveal: bool) {
    let secret = (gvr.group.is_empty() && gvr.resource == "secrets")
        || (obj["apiVersion"] == "v1" && obj["kind"] == "Secret");
    if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
        if secret
            && !reveal
            && let Some(a) = meta.get_mut("annotations").and_then(Value::as_object_mut)
        {
            a.remove(LAST_APPLIED_ANNOTATION);
        }
    }
    if !secret || reveal {
        return;
    }
    for field in ["data", "stringData"] {
        match obj.get_mut(field) {
            Some(Value::Object(map)) => {
                for v in map.values_mut() {
                    *v = Value::String("<redacted>".into());
                }
            }
            // Not the shape the API defines: withhold all of it.
            Some(other) if !other.is_null() => *other = Value::String("<redacted>".into()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn secrets_lose_values_but_keep_keys() {
        let mut s = json!({
            "metadata": {"name": "s", "managedFields": [1],
                "annotations": {LAST_APPLIED_ANNOTATION: "{\"data\":{\"k\":\"aGk=\"}}", "a": "b"}},
            "data": {"k": "aGk="}, "stringData": {"p": "hunter2"},
        });
        sanitize(&mut s, &Gvr::core("v1", "secrets"), false);
        let text = s.to_string();
        assert!(
            !text.contains("aGk=") && !text.contains("hunter2"),
            "{text}"
        );
        assert!(!text.contains("managedFields"));
        assert_eq!(s["data"]["k"], "<redacted>");
        assert_eq!(s["metadata"]["annotations"]["a"], "b");
    }

    #[test]
    fn other_objects_keep_data() {
        let mut c = json!({"kind": "ConfigMap", "metadata": {}, "data": {"k": "v"}});
        sanitize(&mut c, &Gvr::core("v1", "configmaps"), false);
        assert_eq!(c["data"]["k"], "v");
    }
}
