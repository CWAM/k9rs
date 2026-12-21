//! Workload operations: scale, restart, set image, rollback.

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{DynamicObject, ListParams, Patch, PatchParams};
use serde_json::{Value, json};

use super::{OpError, OpOutcome, OpResult, api_for, display_target, object_path};

/// Annotation `kubectl rollout restart` sets on the pod template.
pub const RESTARTED_AT: &str = "kubectl.kubernetes.io/restartedAt";
/// Revision annotation maintained by the deployment controller.
const REVISION: &str = "deployment.kubernetes.io/revision";
/// Label the deployment controller adds to ReplicaSet templates.
const TEMPLATE_HASH: &str = "pod-template-hash";

fn to_json(obj: &DynamicObject) -> Result<Value, OpError> {
    serde_json::to_value(obj).map_err(|e| OpError::Api(e.to_string()))
}

/// Set the replica count through the `/scale` subresource (merge patch).
///
/// Works for anything exposing `scale` (deployments, statefulsets, replicasets,
/// replication controllers, and CRDs that implement it).
pub async fn scale(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    replicas: i32,
) -> OpResult {
    if replicas < 0 {
        return Err(OpError::Invalid(format!(
            "replicas must be >= 0, got {replicas}"
        )));
    }
    let target = display_target(gvr, ns, name);
    api_for(client, gvr, ns)
        .patch_scale(
            name,
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {"replicas": replicas}})),
        )
        .await
        .map_err(|e| OpError::from_kube(e, &target))?;
    Ok(OpOutcome::new(format!("Scaled {target} to {replicas}")))
}

/// Rolling restart (`kubectl rollout restart`): stamp the pod template with
/// [`RESTARTED_AT`] = now (RFC 3339). Deployments, statefulsets and daemonsets.
pub async fn restart(client: &Client, gvr: &Gvr, ns: Option<&str>, name: &str) -> OpResult {
    if !matches!(
        gvr.resource.as_str(),
        "deployments" | "statefulsets" | "daemonsets"
    ) {
        return Err(OpError::Unsupported(format!(
            "restart is not supported for {}",
            gvr.resource
        )));
    }
    let target = display_target(gvr, ns, name);
    let now = jiff::Timestamp::now().to_string();
    let patch = json!({"spec": {"template": {"metadata": {"annotations": {RESTARTED_AT: now}}}}});
    api_for(client, gvr, ns)
        .patch(name, &PatchParams::default(), &Patch::Merge(patch))
        .await
        .map_err(|e| OpError::from_kube(e, &target))?;
    Ok(OpOutcome::new(format!("Restarted {target}")))
}

/// JSON pointer segments to the pod spec of a kind, if it has one.
fn pod_spec_path(gvr: &Gvr) -> Option<&'static [&'static str]> {
    match gvr.resource.as_str() {
        "pods" => Some(&["spec"]),
        "deployments"
        | "statefulsets"
        | "daemonsets"
        | "replicasets"
        | "replicationcontrollers"
        | "jobs" => Some(&["spec", "template", "spec"]),
        "cronjobs" => Some(&["spec", "jobTemplate", "spec", "template", "spec"]),
        _ => None,
    }
}

/// Change the image of one container (or init container) with a
/// strategic-merge patch. The object is read first so a wrong container name
/// is reported as such instead of silently adding a container.
///
/// Pods only accept image changes; jobs' templates are immutable, so the API
/// server's rejection is surfaced as [`OpError::Invalid`].
pub async fn set_image(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    container: &str,
    image: &str,
) -> OpResult {
    let target = display_target(gvr, ns, name);
    let path = pod_spec_path(gvr).ok_or_else(|| {
        OpError::Unsupported(format!("set image is not supported for {}", gvr.resource))
    })?;
    if image.trim().is_empty() {
        return Err(OpError::Invalid("image must not be empty".into()));
    }
    let api = api_for(client, gvr, ns);
    let obj = to_json(
        &api.get(name)
            .await
            .map_err(|e| OpError::from_kube(e, &target))?,
    )?;
    let spec = path.iter().try_fold(&obj, |v, k| v.get(*k));
    let field = ["containers", "initContainers"].into_iter().find(|f| {
        spec.and_then(|s| s.get(*f))
            .and_then(Value::as_array)
            .is_some_and(|cs| {
                cs.iter()
                    .any(|c| c.get("name").and_then(Value::as_str) == Some(container))
            })
    });
    let Some(field) = field else {
        return Err(OpError::NotFound(format!(
            "container {container:?} not found in {target}"
        )));
    };
    let mut patch = json!({field: [{"name": container, "image": image}]});
    for key in path.iter().rev() {
        patch = json!({*key: patch});
    }
    api.patch(name, &PatchParams::default(), &Patch::Strategic(patch))
        .await
        .map_err(|e| OpError::from_kube(e, &target))?;
    Ok(OpOutcome::new(format!(
        "Set image of {container} in {target} to {image}"
    )))
}

fn revision_of(obj: &Value) -> Option<i64> {
    obj.pointer("/metadata/annotations")?
        .get(REVISION)?
        .as_str()?
        .parse()
        .ok()
}

/// A pod template without the controller-injected hash label, for comparison
/// and for copying back.
fn clean_template(template: &Value) -> Value {
    let mut t = template.clone();
    if let Some(labels) = t
        .pointer_mut("/metadata/labels")
        .and_then(Value::as_object_mut)
    {
        labels.remove(TEMPLATE_HASH);
    }
    t
}

/// Roll a deployment back to `to_revision` (`0` = the previous revision), like
/// `kubectl rollout undo`: find the owned ReplicaSet carrying that revision
/// and replace the deployment's pod template with its template (minus
/// `pod-template-hash`) via a JSON patch.
///
/// Caveats: only the pod template is restored (not replicas, strategy or
/// other spec fields), exactly as kubectl does; history depends on
/// `revisionHistoryLimit`, so old revisions may be gone; a paused deployment
/// accepts the patch but does not roll out until resumed.
pub async fn undo_deployment(client: &Client, ns: &str, name: &str, to_revision: i64) -> OpResult {
    let target = format!("deployment {ns}/{name}");
    let dep = to_json(
        &api_for(client, &Gvr::deployments(), Some(ns))
            .get(name)
            .await
            .map_err(|e| OpError::from_kube(e, &target))?,
    )?;
    let uid = dep.pointer("/metadata/uid").and_then(Value::as_str);

    let mut lp = ListParams::default();
    if let Some(sel) = dep
        .pointer("/spec/selector/matchLabels")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        let sel: Vec<String> = sel
            .iter()
            .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
            .collect();
        lp = lp.labels(&sel.join(","));
    }
    let list = api_for(client, &Gvr::replicasets(), Some(ns))
        .list(&lp)
        .await
        .map_err(|e| OpError::from_kube(e, &format!("replicasets in {ns}")))?;

    let mut owned: Vec<(i64, Value)> = Vec::new();
    for rs in &list.items {
        let rs = to_json(rs)?;
        let is_owned = rs
            .pointer("/metadata/ownerReferences")
            .and_then(Value::as_array)
            .is_some_and(|refs| {
                refs.iter().any(|r| {
                    r.get("kind").and_then(Value::as_str) == Some("Deployment")
                        && match uid {
                            Some(uid) => r.get("uid").and_then(Value::as_str) == Some(uid),
                            None => r.get("name").and_then(Value::as_str) == Some(name),
                        }
                })
            });
        if let (true, Some(rev)) = (is_owned, revision_of(&rs)) {
            owned.push((rev, rs));
        }
    }
    owned.sort_by_key(|(rev, _)| std::cmp::Reverse(*rev));

    let (rev, rs) = if to_revision == 0 {
        owned.into_iter().nth(1).ok_or_else(|| {
            OpError::Precondition(format!("no previous revision of {target} to roll back to"))
        })?
    } else {
        owned
            .into_iter()
            .find(|(rev, _)| *rev == to_revision)
            .ok_or_else(|| OpError::NotFound(format!("revision {to_revision} of {target}")))?
    };
    let template = clean_template(rs.pointer("/spec/template").ok_or_else(|| {
        OpError::Invalid(format!("replicaset of revision {rev} has no pod template"))
    })?);
    if dep
        .pointer("/spec/template")
        .is_some_and(|t| clean_template(t) == template)
    {
        return Err(OpError::Precondition(format!(
            "{target} already matches revision {rev}"
        )));
    }

    let body = serde_json::to_vec(&json!([
        {"op": "replace", "path": "/spec/template", "value": template}
    ]))
    .map_err(|e| OpError::Api(e.to_string()))?;
    let req = http::Request::patch(object_path(&Gvr::deployments(), Some(ns), name))
        .header(http::header::CONTENT_TYPE, "application/json-patch+json")
        .body(body)
        .map_err(|e| OpError::Api(e.to_string()))?;
    client
        .request::<DynamicObject>(req)
        .await
        .map_err(|e| OpError::from_kube(e, &target))?;
    Ok(OpOutcome::new(format!(
        "Rolled back {target} to revision {rev}"
    )))
}

/// k9s' ReplicaSet rollback (`ctrl-l`): roll the owning deployment back to
/// *this* ReplicaSet's revision. Refuses the live ReplicaSet (replicas > 0).
pub async fn rollback_replicaset(client: &Client, ns: &str, rs_name: &str) -> OpResult {
    let target = format!("replicaset {ns}/{rs_name}");
    let rs = to_json(
        &api_for(client, &Gvr::replicasets(), Some(ns))
            .get(rs_name)
            .await
            .map_err(|e| OpError::from_kube(e, &target))?,
    )?;
    if rs
        .pointer("/status/replicas")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        != 0
    {
        return Err(OpError::Precondition(
            "cannot roll back to the current (active) replicaset".into(),
        ));
    }
    let revision = revision_of(&rs)
        .ok_or_else(|| OpError::Precondition(format!("{target} has no {REVISION} annotation")))?;
    let owner = rs
        .pointer("/metadata/ownerReferences")
        .and_then(Value::as_array)
        .and_then(|refs| {
            refs.iter().find(|r| {
                r.get("controller").and_then(Value::as_bool) == Some(true)
                    && r.get("kind").and_then(Value::as_str) == Some("Deployment")
            })
        })
        .and_then(|r| r.get("name").and_then(Value::as_str))
        .ok_or_else(|| OpError::Unsupported(format!("{target} is not owned by a deployment")))?;
    undo_deployment(client, ns, owner, revision).await
}
