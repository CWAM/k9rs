//! Server-side apply and the edit round-trip.
//!
//! # Edit design (ADR-0004)
//!
//! [`edit_prepare`] strips `managedFields` (noise; SSA rejects it in the
//! body) and `status` (not user-editable on the main resource) and **keeps
//! `metadata.resourceVersion`**. Sending it back makes the API server reject
//! the apply with 409 ([`OpError::Stale`]) if the object changed while the
//! user was in the editor, the same optimistic concurrency `kubectl edit` has.
//! Dropping it would silently overwrite concurrent changes.
//!
//! [`edit_apply`] does **not** apply the whole edited document. That would
//! make k9rs the owner of every defaulted field in the object and produce
//! spurious conflicts later. It diffs `original` against `edited` and applies
//! only the changed/added parts (plus identity and `resourceVersion`) with
//! server-side apply. Fields the user *deleted* cannot be expressed in an
//! apply configuration, so they are removed by a follow-up JSON merge patch
//! with `null`s. Lists are replaced whole when they differ.

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{DynamicObject, Patch, PatchParams};
use serde_json::{Map, Value};

use super::{OpError, OpOutcome, OpResult, api_for, display_target};

/// Options for server-side apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOpts {
    /// Field manager name; default `k9rs`.
    pub field_manager: String,
    /// Take over fields owned by other managers instead of failing.
    pub force_conflicts: bool,
}

impl Default for ApplyOpts {
    fn default() -> Self {
        Self {
            field_manager: "k9rs".to_owned(),
            force_conflicts: false,
        }
    }
}

fn parse_manifest(manifest: &str) -> Result<Value, OpError> {
    let v: Value = serde_saphyr::from_str(manifest)
        .map_err(|e| OpError::Invalid(format!("not valid YAML: {e}")))?;
    if !v.is_object() {
        return Err(OpError::Invalid("manifest must be a mapping".into()));
    }
    Ok(v)
}

/// Server-side apply a YAML/JSON manifest to the object `gvr` + name from the
/// manifest, with field manager `opts.field_manager`.
///
/// `ns` overrides `metadata.namespace`; with `None` the manifest's namespace
/// is used (cluster-scoped kinds have none). `managedFields` is removed from
/// the body. A conflict yields [`OpError::FieldConflicts`] listing every
/// contested field and its manager; retry with `force_conflicts`.
pub async fn apply_yaml(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    manifest: &str,
    opts: &ApplyOpts,
) -> OpResult {
    let mut doc = parse_manifest(manifest)?;
    apply_value(client, gvr, ns, &mut doc, opts).await
}

async fn apply_value(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    doc: &mut Value,
    opts: &ApplyOpts,
) -> OpResult {
    for key in ["apiVersion", "kind"] {
        if doc.get(key).and_then(Value::as_str).is_none() {
            return Err(OpError::Invalid(format!("manifest has no `{key}`")));
        }
    }
    let name = doc
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .ok_or_else(|| OpError::Invalid("manifest has no metadata.name".into()))?
        .to_owned();
    let manifest_ns = doc
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let ns = ns.map(str::to_owned).or(manifest_ns);
    if let Some(meta) = doc.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    let target = display_target(gvr, ns.as_deref(), &name);

    let mut pp = PatchParams::apply(&opts.field_manager);
    if opts.force_conflicts {
        pp = pp.force();
    }
    api_for(client, gvr, ns.as_deref())
        .patch(&name, &pp, &Patch::Apply(&*doc))
        .await
        .map_err(|e| OpError::from_kube(e, &target))?;
    let mut out = OpOutcome::new(format!("Applied {target}"));
    if opts.force_conflicts {
        out = out.warn("conflicting fields were taken over from other managers");
    }
    Ok(out)
}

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
    serde_saphyr::to_string(&v).unwrap_or_else(|_| v.to_string())
}

/// Apply the user's edit: see the module docs for what exactly is sent.
///
/// Returns an outcome saying "no changes" (and sends nothing) when
/// `edited` is semantically equal to `original`.
pub async fn edit_apply(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    original: &str,
    edited: &str,
    opts: &ApplyOpts,
) -> OpResult {
    let orig = parse_manifest(original)?;
    let new = parse_manifest(edited)?;
    let Some(mut changes) = diff_apply(&orig, &new) else {
        let name = new
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Ok(OpOutcome::new(format!(
            "No changes to {}",
            display_target(gvr, ns, name)
        )));
    };
    // Identity fields are mandatory in the apply configuration.
    for key in ["apiVersion", "kind"] {
        if let Some(v) = new.get(key) {
            changes[key] = v.clone();
        }
    }
    let meta = changes.as_object_mut().map(|m| {
        m.entry("metadata")
            .or_insert_with(|| Value::Object(Map::new()))
    });
    if let Some(Value::Object(meta)) = meta {
        for key in ["name", "namespace", "resourceVersion"] {
            if let Some(v) = new.pointer(&format!("/metadata/{key}")) {
                meta.insert(key.to_owned(), v.clone());
            }
        }
    }
    let removals = removal_patch(&orig, &new);
    let mut out = apply_value(client, gvr, ns, &mut changes, opts).await?;
    if let Some(removals) = removals {
        let name = new
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        api_for(client, gvr, ns)
            .patch(name, &PatchParams::default(), &Patch::Merge(removals))
            .await
            .map_err(|e| OpError::from_kube(e, &display_target(gvr, ns, name)))?;
    }
    out.message = out.message.replacen("Applied", "Edited", 1);
    Ok(out)
}

/// The parts of `new` that differ from `old` (changed or added), as a sparse
/// document; `None` when nothing changed or was added.
fn diff_apply(old: &Value, new: &Value) -> Option<Value> {
    match (old, new) {
        (Value::Object(o), Value::Object(n)) => {
            let mut out = Map::new();
            for (k, nv) in n {
                match o.get(k) {
                    None => {
                        out.insert(k.clone(), nv.clone());
                    }
                    Some(ov) => {
                        if let Some(d) = diff_apply(ov, nv) {
                            out.insert(k.clone(), d);
                        }
                    }
                }
            }
            (!out.is_empty()).then_some(Value::Object(out))
        }
        _ => (old != new).then(|| new.clone()),
    }
}

/// A merge patch nulling map keys present in `old` but absent in `new`.
fn removal_patch(old: &Value, new: &Value) -> Option<Value> {
    let (Value::Object(o), Value::Object(n)) = (old, new) else {
        return None;
    };
    let mut out = Map::new();
    for (k, ov) in o {
        match n.get(k) {
            None if k != "status" && k != "managedFields" => {
                out.insert(k.clone(), Value::Null);
            }
            Some(nv) => {
                if let Some(d) = removal_patch(ov, nv) {
                    out.insert(k.clone(), d);
                }
            }
            None => {}
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Compile-time check that `DynamicObject` is what apply returns.
#[allow(dead_code)]
type _Applied = DynamicObject;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prepare_strips_noise_keeps_rv() {
        let obj = json!({"apiVersion":"v1","kind":"ConfigMap","status":{"x":1},
            "metadata":{"name":"a","resourceVersion":"7","managedFields":[{}]},"data":{"k":"v"}});
        let text = edit_prepare(&obj);
        assert!(!text.contains("managedFields") && !text.contains("status"));
        assert!(text.contains("resourceVersion"));
    }

    #[test]
    fn diff_is_sparse() {
        let old = json!({"a":{"b":1,"c":2},"l":[1,2]});
        let new = json!({"a":{"b":1,"c":3},"l":[1,2,3],"n":true});
        assert_eq!(
            diff_apply(&old, &new),
            Some(json!({"a":{"c":3},"l":[1,2,3],"n":true}))
        );
        assert_eq!(diff_apply(&old, &old), None);
    }

    #[test]
    fn removals_become_nulls() {
        let old = json!({"metadata":{"labels":{"a":"1","b":"2"}},"status":{"x":1}});
        let new = json!({"metadata":{"labels":{"a":"1"}}});
        assert_eq!(
            removal_patch(&old, &new),
            Some(json!({"metadata":{"labels":{"b":null}}}))
        );
    }
}
