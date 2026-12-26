//! What keeps Secret values out of views nobody asked to decode. The one owner
//! for the TUI and the MCP server.

use k9rs_core::Gvr;
use serde_json::Value;

use crate::diff::LAST_APPLIED_ANNOTATION;
use crate::strip::strip_managed_fields;

/// What a redacted Secret value reads as.
const REDACTED: &str = "<redacted>";

/// An object counts as a Secret if it was fetched as `v1/secrets` (list items
/// carry no `kind`) or says it is one.
#[must_use]
pub fn is_secret(obj: &Value, gvr: &Gvr) -> bool {
    (gvr.group.is_empty() && gvr.resource == "secrets")
        || (obj["apiVersion"] == "v1" && obj["kind"] == "Secret")
}

/// Remove the last-applied annotation of a Secret: it repeats the data, and for
/// one applied with `stringData` it does so in plain text. Returns whether
/// there was one to remove. Other objects are left alone.
pub fn drop_secret_last_applied(obj: &mut Value, gvr: &Gvr) -> bool {
    is_secret(obj, gvr)
        && obj
            .pointer_mut("/metadata/annotations")
            .and_then(Value::as_object_mut)
            .is_some_and(|a| a.remove(LAST_APPLIED_ANNOTATION).is_some())
}

/// Replace every value of a Secret, keeping the keys, and drop its last-applied
/// annotation. Other objects are left alone.
pub fn redact_secret(obj: &mut Value, gvr: &Gvr) {
    if !is_secret(obj, gvr) {
        return;
    }
    drop_secret_last_applied(obj, gvr);
    for field in ["data", "stringData"] {
        match obj.get_mut(field) {
            Some(Value::Object(map)) => {
                for v in map.values_mut() {
                    *v = Value::String(REDACTED.into());
                }
            }
            // Not the shape the API defines: withhold all of it.
            Some(other) if !other.is_null() => *other = Value::String(REDACTED.into()),
            _ => {}
        }
    }
}

/// [`redact_secret`] for a comparison with the last-applied configuration: the
/// annotation stays, redacted the same way, so there is still a left side.
pub fn redact_secret_keeping_last_applied(obj: &mut Value, gvr: &Gvr) {
    if !is_secret(obj, gvr) {
        return;
    }
    let applied = crate::diff::last_applied(obj).map(|mut a| {
        redact_secret(&mut a, gvr);
        a.to_string()
    });
    redact_secret(obj, gvr);
    if let (Some(applied), Some(a)) = (
        applied,
        obj.pointer_mut("/metadata/annotations")
            .and_then(Value::as_object_mut),
    ) {
        a.insert(LAST_APPLIED_ANNOTATION.to_owned(), Value::String(applied));
    }
}

/// Strip `managedFields` and, unless `reveal`, redact Secret payloads.
pub fn sanitize(obj: &mut Value, gvr: &Gvr, reveal: bool) {
    strip_managed_fields(obj);
    if !reveal {
        redact_secret(obj, gvr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn secret() -> Value {
        json!({
            "metadata": {"name": "s", "managedFields": [1],
                "annotations": {LAST_APPLIED_ANNOTATION:
                    "{\"apiVersion\":\"v1\",\"kind\":\"Secret\",\"stringData\":{\"p\":\"hunter2\"}}",
                    "a": "b"}},
            "data": {"k": "aGk="}, "stringData": {"p": "hunter2"},
        })
    }

    #[test]
    fn secrets_lose_values_but_keep_keys() {
        let gvr = Gvr::core("v1", "secrets");
        let mut s = secret();
        sanitize(&mut s, &gvr, false);
        let text = s.to_string();
        assert!(
            !text.contains("aGk=") && !text.contains("hunter2"),
            "{text}"
        );
        assert!(!text.contains("managedFields"));
        assert_eq!(s["data"]["k"], "<redacted>");
        assert_eq!(s["metadata"]["annotations"]["a"], "b");

        let mut kept = secret();
        redact_secret_keeping_last_applied(&mut kept, &gvr);
        let text = kept.to_string();
        assert!(
            !text.contains("aGk=") && !text.contains("hunter2"),
            "{text}"
        );
        assert!(crate::diff::last_applied(&kept).is_some(), "{text}");

        // Only secrets are redacted.
        let mut c = json!({"kind": "ConfigMap", "metadata": {}, "data": {"k": "v"}});
        sanitize(&mut c, &Gvr::core("v1", "configmaps"), false);
        assert_eq!(c["data"]["k"], "v");
    }
}
