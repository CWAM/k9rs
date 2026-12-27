//! The edit round-trip (ADR-0004), with the semantics of `kubectl edit`.
//!
//! [`edit_prepare`] makes the text for the editor: `managedFields` (noise) and
//! `status` (not editable on the main resource) are left out,
//! `metadata.resourceVersion` is kept.
//!
//! [`edit_save`] sends **what the user changed**, and nothing else, as a JSON
//! merge patch ([`edit_patch`]): changed and added fields with their new value,
//! removed fields as `null`, a changed list whole. The patch carries the
//! `resourceVersion` the edit started from, so the server answers `409`
//! ([`OpError::Stale`]) if the object changed while the user was in the editor.
//!
//! This is deliberately not server-side apply: an apply configuration says what
//! its field manager wants to own, so a later apply without an earlier edit's
//! field would remove that field again.

use k9rs_core::Gvr;
use k9rs_core::json::to_yaml;
use kube::Client;
use kube::api::{Patch, PatchParams};
use serde_json::{Map, Value};

use super::{OpError, OpOutcome, OpResult, api_for, display_target};

/// The field manager an edit's changes are recorded under.
pub const EDIT_MANAGER: &str = "k9rs-edit";

/// Produce the text to put in the editor: the object as YAML without
/// `metadata.managedFields` and `status`; `resourceVersion` is kept (see the
/// module docs).
pub fn edit_prepare(obj: &Value) -> String {
    let mut v = obj.clone();
    if let Some(m) = v.as_object_mut() {
        m.remove("status");
    }
    if let Some(meta) = v.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    to_yaml(&v)
}

/// Send the user's edit of `original` (as [`edit_prepare`] wrote it) into
/// `edited`: see the module docs.
///
/// Returns an outcome saying "No changes" (and sends nothing) when the two do
/// not differ.
///
/// # Errors
/// Either text is not a YAML mapping, the edit renames the object, or the
/// server refuses the patch.
pub async fn edit_save(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    original: &str,
    edited: &str,
) -> OpResult {
    let original = parse_manifest(original)?;
    let edited = parse_manifest(edited)?;
    let name = original
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .ok_or_else(|| OpError::Invalid("the object has no metadata.name".into()))?;
    let target = display_target(gvr, ns, name);
    let Some(patch) = edit_patch(&original, &edited)? else {
        return Ok(OpOutcome::new(format!("No changes to {target}")));
    };
    let params = PatchParams {
        field_manager: Some(EDIT_MANAGER.to_owned()),
        ..PatchParams::default()
    };
    api_for(client, gvr, ns)
        .patch(name, &params, &Patch::Merge(patch))
        .await
        .map_err(|e| OpError::from_kube(e, &target))?;
    Ok(OpOutcome::new(format!("Edited {target}")))
}

pub(super) fn parse_manifest(manifest: &str) -> Result<Value, OpError> {
    let v: Value = serde_saphyr::from_str(manifest)
        .map_err(|e| OpError::Invalid(format!("not valid YAML: {e}")))?;
    if !v.is_object() {
        return Err(OpError::Invalid("manifest must be a mapping".into()));
    }
    Ok(v)
}

/// The JSON merge patch (RFC 7386) that turns `original` into `edited`, with
/// the `resourceVersion` of `original`; `None` when nothing differs.
///
/// Only what differs is in it: a field neither side has, such as an annotation
/// kept out of the editor, stays as it is on the server. For the same reason
/// removing the whole `metadata.annotations` block removes the annotations it
/// held one by one.
///
/// # Errors
/// The edit changes what identifies the object.
pub fn edit_patch(original: &Value, edited: &Value) -> Result<Option<Value>, OpError> {
    for path in [
        "/apiVersion",
        "/kind",
        "/metadata/name",
        "/metadata/namespace",
    ] {
        if original.pointer(path) != edited.pointer(path) {
            let field = path[1..].replace('/', ".");
            return Err(OpError::Invalid(format!("{field} cannot be changed")));
        }
    }
    let prepared = |v: &Value| {
        let mut v = v.clone();
        if let Some(meta) = v.get_mut("metadata").and_then(Value::as_object_mut) {
            meta.remove("resourceVersion");
            meta.remove("managedFields");
            let gone = meta.get("annotations").is_none_or(Value::is_null);
            if gone && original.pointer("/metadata/annotations").is_some() {
                meta.insert("annotations".into(), Value::Object(Map::new()));
            }
        }
        v
    };
    let Some(mut patch) = diff(&prepared(original), &prepared(edited)) else {
        return Ok(None);
    };
    if let (Some(version), Some(patch)) = (
        original.pointer("/metadata/resourceVersion"),
        patch.as_object_mut(),
    ) {
        let meta = patch
            .entry("metadata")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(meta) = meta.as_object_mut() {
            meta.insert("resourceVersion".into(), version.clone());
        }
    }
    Ok(Some(patch))
}

/// The merge patch from `old` to `new`.
fn diff(old: &Value, new: &Value) -> Option<Value> {
    let (Value::Object(o), Value::Object(n)) = (old, new) else {
        return (old != new).then(|| new.clone());
    };
    let mut out = Map::new();
    for (k, nv) in n {
        match o.get(k) {
            // A new key without a value removes nothing.
            None if nv.is_null() => {}
            None => {
                out.insert(k.clone(), nv.clone());
            }
            Some(ov) => {
                if let Some(d) = diff(ov, nv) {
                    out.insert(k.clone(), d);
                }
            }
        }
    }
    for k in o.keys().filter(|k| !n.contains_key(*k)) {
        out.insert(k.clone(), Value::Null);
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object() -> Value {
        json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "n", "resourceVersion": "7",
                "labels": {"a": "1", "b": "2"}},
            "spec": {"replicas": 1, "paused": false,
                "template": {"spec": {"containers": [
                    {"name": "a", "image": "i:1"}, {"name": "b", "image": "j:1"}]}}}})
    }

    fn patch(change: impl FnOnce(&mut Value)) -> Option<Value> {
        let original = object();
        let mut edited = original.clone();
        change(&mut edited);
        edit_patch(&original, &edited).expect("allowed")
    }

    #[test]
    fn a_patch_holds_the_change_and_the_version_it_was_made_on() {
        assert_eq!(
            patch(|o| o["spec"]["replicas"] = json!(3)),
            Some(json!({"metadata": {"resourceVersion": "7"}, "spec": {"replicas": 3}}))
        );
        // Removed fields are null, nested ones too.
        assert_eq!(
            patch(|o| {
                o["metadata"]["labels"] = json!({"a": "1"});
                o["spec"].as_object_mut().unwrap().remove("paused");
            }),
            Some(
                json!({"metadata": {"labels": {"b": null}, "resourceVersion": "7"},
                        "spec": {"paused": null}})
            )
        );
        // A list is replaced whole.
        assert_eq!(
            patch(|o| o["spec"]["template"]["spec"]["containers"][0]["image"] = json!("i:2")),
            Some(json!({"metadata": {"resourceVersion": "7"},
                "spec": {"template": {"spec": {"containers": [
                    {"name": "a", "image": "i:2"}, {"name": "b", "image": "j:1"}]}}}}))
        );
        assert_eq!(patch(|_| {}), None);
        // The version line is no change, edited or deleted.
        assert_eq!(
            patch(|o| o["metadata"]["resourceVersion"] = json!("1")),
            None
        );
        let meta = |o: &mut Value| {
            o["metadata"]
                .as_object_mut()
                .unwrap()
                .remove("resourceVersion");
        };
        assert_eq!(patch(meta), None);
    }

    #[test]
    fn annotations_are_removed_one_by_one() {
        let mut original = object();
        original["metadata"]["annotations"] = json!({"x": "1", "y": "2"});
        for edited in [object(), {
            let mut o = object();
            o["metadata"]["annotations"] = Value::Null;
            o
        }] {
            assert_eq!(
                edit_patch(&original, &edited).expect("allowed"),
                Some(json!({"metadata": {"annotations": {"x": null, "y": null},
                                         "resourceVersion": "7"}}))
            );
        }
        // Neither side shows any: nothing is said about them.
        let changed = patch(|o| o["spec"]["replicas"] = json!(2)).expect("changed");
        assert!(
            changed["metadata"].get("annotations").is_none(),
            "{changed}"
        );
    }

    #[test]
    fn successive_edits_send_only_their_own_change() {
        let first = object();
        let mut scaled = first.clone();
        scaled["spec"]["replicas"] = json!(3);
        // What the server holds then, and the second edit starts from.
        let mut now = scaled.clone();
        now["metadata"]["resourceVersion"] = json!("8");
        let mut relabelled = now.clone();
        relabelled["metadata"]["labels"]["a"] = json!("new");
        let second = edit_patch(&now, &relabelled).expect("allowed");
        assert_eq!(
            second,
            Some(json!({"metadata": {"labels": {"a": "new"}, "resourceVersion": "8"}}))
        );
    }

    #[test]
    fn the_identity_cannot_change() {
        let original = object();
        for (path, field) in [("/metadata/name", "metadata.name"), ("/kind", "kind")] {
            let mut edited = original.clone();
            *edited.pointer_mut(path).expect("field") = json!("other");
            let err = edit_patch(&original, &edited).expect_err("refused");
            assert!(err.to_string().contains(field), "{err}");
        }
    }
}
