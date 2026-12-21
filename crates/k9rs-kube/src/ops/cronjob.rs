//! CronJob trigger and suspend.

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{DynamicObject, Patch, PatchParams, PostParams};
use serde_json::{Value, json};

use super::{OpError, OpOutcome, OpResult, api_for, rand_suffix};

/// Annotation `kubectl create job --from=cronjob/…` also sets.
const INSTANTIATE: &str = "cronjob.kubernetes.io/instantiate";
/// Longest CronJob name prefix that leaves room for `-manual-xxxxx` in 63 chars.
const MAX_PREFIX: usize = 63 - "-manual-".len() - 5;

/// Create a Job from a CronJob's template, as `kubectl create job --from`.
///
/// The Job is named `<cronjob>-manual-<rand5>`, carries the template's labels
/// and annotations plus `cronjob.kubernetes.io/instantiate: manual`, and has
/// the CronJob as controller owner so it is garbage-collected with it.
pub async fn cronjob_trigger(client: &Client, ns: &str, name: &str) -> OpResult {
    let gvr = Gvr::cronjobs();
    let cj = api_for(client, &gvr, Some(ns))
        .get(name)
        .await
        .map_err(|e| OpError::from_kube(e, &format!("cronjob {ns}/{name}")))?;
    let cj = serde_json::to_value(&cj).map_err(|e| OpError::Api(e.to_string()))?;
    let uid = cj.pointer("/metadata/uid").and_then(Value::as_str);
    let template = cj
        .pointer("/spec/jobTemplate")
        .ok_or_else(|| OpError::Invalid(format!("cronjob {ns}/{name} has no jobTemplate")))?;

    let prefix: String = name.chars().take(MAX_PREFIX).collect();
    let job_name = format!("{prefix}-manual-{}", rand_suffix(5));

    let mut annotations = template
        .pointer("/metadata/annotations")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    annotations.insert(INSTANTIATE.to_owned(), json!("manual"));
    let labels = template
        .pointer("/metadata/labels")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let mut owner = json!({
        "apiVersion": gvr.api_version(),
        "kind": "CronJob",
        "name": name,
        "controller": true,
        "blockOwnerDeletion": true,
    });
    if let Some(uid) = uid {
        owner["uid"] = json!(uid);
    }
    let job = json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": job_name,
            "namespace": ns,
            "labels": labels,
            "annotations": annotations,
            "ownerReferences": [owner],
        },
        "spec": template.get("spec").cloned().unwrap_or_else(|| json!({})),
    });
    let job: DynamicObject =
        serde_json::from_value(job).map_err(|e| OpError::Invalid(e.to_string()))?;
    api_for(client, &Gvr::jobs(), Some(ns))
        .create(&PostParams::default(), &job)
        .await
        .map_err(|e| OpError::from_kube(e, &format!("job {ns}/{job_name}")))?;
    Ok(OpOutcome::new(format!(
        "Triggered job {ns}/{job_name} from cronjob {name}"
    )))
}

/// Suspend or resume a CronJob (`spec.suspend`).
pub async fn cronjob_suspend(client: &Client, ns: &str, name: &str, suspend: bool) -> OpResult {
    api_for(client, &Gvr::cronjobs(), Some(ns))
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {"suspend": suspend}})),
        )
        .await
        .map_err(|e| OpError::from_kube(e, &format!("cronjob {ns}/{name}")))?;
    let verb = if suspend { "Suspended" } else { "Resumed" };
    Ok(OpOutcome::new(format!("{verb} cronjob {ns}/{name}")))
}
