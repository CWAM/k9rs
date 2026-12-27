//! Server-side apply of whole manifests (`:apply`, `:create`). Editing a live
//! object is a different thing: see [`super::edit`].

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{Patch, PatchParams};
use serde_json::Value;

use super::edit::parse_manifest;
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
