//! Flux CD and Argo CD actions (ADR-0012): each one is a JSON merge patch of
//! the object, the change the `flux` CLI or the Argo CD API server would make;
//! neither that CLI nor the Argo CD API server is needed.
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>,
//! src/app/helpers.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola
//! Milojević: these actions as plain patches, and keeping an Application's
//! automated policy in an annotation while auto-sync is off. Written anew for
//! k9rs; the field and annotation names are the Flux and Argo CD API.
//!
//! The patches are built by pure functions (tested below); the `async` ones
//! send them. Those that depend on the object as it was read pin its
//! `metadata.resourceVersion`, and on a `409 Conflict` read it again and try
//! once more.

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{Patch, PatchParams};
use serde_json::{Value, json};

use super::{OpError, OpOutcome, OpResult, api_for};

/// Asks a Flux controller to reconcile an object now.
pub const FLUX_REQUESTED_AT: &str = "reconcile.fluxcd.io/requestedAt";
/// With [`FLUX_REQUESTED_AT`] of the same value, asks for a forced reconcile
/// (a Helm release is upgraded even when nothing changed).
pub const FLUX_FORCE_AT: &str = "reconcile.fluxcd.io/forceAt";
/// How the Flux Operator's kinds pause: `disabled` or `enabled`.
pub const FLUX_OPERATOR_RECONCILE: &str = "fluxcd.controlplane.io/reconcile";
/// Asks the Argo CD application controller to compare with Git again
/// (`normal`), also dropping its manifest cache (`hard`).
pub const ARGOCD_REFRESH: &str = "argocd.argoproj.io/refresh";
/// Where k9rs keeps an Application's `spec.syncPolicy.automated` (as JSON)
/// while auto-sync is off.
pub const AUTOMATED_STASH: &str = "k9rs.dev/argocd-automated";
/// Where k9rs keeps an ApplicationSet's `spec.syncPolicy.applicationsSync` (as
/// JSON, `null` when it was unset) while it is paused.
pub const APPLICATIONS_SYNC_STASH: &str = "k9rs.dev/argocd-applications-sync";
/// The `applicationsSync` policy of a paused ApplicationSet: Applications are
/// created but never changed or deleted.
const PAUSED_APPLICATIONS_SYNC: &str = "create-only";
/// Who started a sync, as the Argo CD UI shows it.
const SYNC_USER: &str = "k9rs";
/// Why a sync is refused.
pub const OPERATION_IN_PROGRESS: &str = "an operation is already in progress";

/// Is `gvr` a kind of the Flux Operator, which pauses through
/// [`FLUX_OPERATOR_RECONCILE`] rather than `spec.suspend`?
#[must_use]
pub fn flux_operator_kind(gvr: &Gvr) -> bool {
    gvr.group == "fluxcd.controlplane.io"
}

/// Is `gvr` a Flux kind (the toolkit controllers, the Flux Operator, the
/// tofu-controller)?
#[must_use]
pub fn flux_kind(gvr: &Gvr) -> bool {
    gvr.group.ends_with(".fluxcd.io") || flux_operator_kind(gvr)
}

/// A patch of `metadata.annotations` (`null` removes one).
fn annotations(pairs: &[(&str, Value)]) -> Value {
    let mut patch = json!({});
    for (key, value) in pairs {
        annotate(&mut patch, key, value.clone());
    }
    patch
}

/// Add annotation `key` to `patch`.
fn annotate(patch: &mut Value, key: &str, value: Value) {
    patch["metadata"]["annotations"][key] = value;
}

/// Reconcile now: [`FLUX_REQUESTED_AT`] = `now`; a forced one also sets
/// [`FLUX_FORCE_AT`] to the same value, which is how the controller knows the
/// two belong together.
#[must_use]
pub fn flux_reconcile_patch(now: &str, force: bool) -> Value {
    let mut pairs = vec![(FLUX_REQUESTED_AT, json!(now))];
    if force {
        pairs.push((FLUX_FORCE_AT, json!(now)));
    }
    annotations(&pairs)
}

/// Suspend or resume a Flux object: `spec.suspend`, or for the Flux
/// Operator's kinds its reconcile annotation. Resuming also asks for a
/// reconcile, so that the object catches up at once (`flux resume` does).
#[must_use]
pub fn flux_suspend_patch(gvr: &Gvr, suspend: bool, now: &str) -> Value {
    if flux_operator_kind(gvr) {
        let state = if suspend { "disabled" } else { "enabled" };
        let mut pairs = vec![(FLUX_OPERATOR_RECONCILE, json!(state))];
        if !suspend {
            pairs.push((FLUX_REQUESTED_AT, json!(now)));
        }
        return annotations(&pairs);
    }
    let mut patch = if suspend {
        json!({})
    } else {
        flux_reconcile_patch(now, false)
    };
    patch["spec"] = json!({"suspend": suspend});
    patch
}

/// Refresh an Argo CD Application, `hard` also dropping the manifest cache.
#[must_use]
pub fn argocd_refresh_patch(hard: bool) -> Value {
    let level = if hard { "hard" } else { "normal" };
    annotations(&[(ARGOCD_REFRESH, json!(level))])
}

/// Is a sync of this Application pending or running? Its top-level
/// `operation` is set until the controller takes it, and
/// `status.operationState.phase` says `Running` or `Terminating` until it ends.
#[must_use]
pub fn operation_in_flight(app: &Value) -> bool {
    app.get("operation").is_some_and(|o| !o.is_null())
        || matches!(
            app.pointer("/status/operationState/phase")
                .and_then(Value::as_str),
            Some("Running" | "Terminating")
        )
}

/// `metadata.resourceVersion` of `obj` into `patch`, so that the patch
/// applies to that version only.
fn pin(mut patch: Value, obj: &Value) -> Value {
    if let Some(rv) = obj
        .pointer("/metadata/resourceVersion")
        .and_then(Value::as_str)
        .filter(|rv| !rv.is_empty())
    {
        patch["metadata"]["resourceVersion"] = json!(rv);
    }
    patch
}

/// `spec.syncPolicy.<field>` of `obj` when it holds something.
fn sync_policy<'a>(obj: &'a Value, field: &str) -> Option<&'a Value> {
    obj.pointer("/spec/syncPolicy")
        .and_then(|p| p.get(field))
        .filter(|v| match v {
            Value::Null => false,
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
            _ => true,
        })
}

/// Start a sync of `app` by setting its top-level `operation`, which is what
/// the Argo CD API server's sync does: `syncOptions` and `retry` come from
/// `spec.syncPolicy` (the controller reads them from the operation only), and
/// the revision is left to the controller. A manual sync prunes only when
/// asked. Refused while [`operation_in_flight`].
pub fn argocd_sync_patch(app: &Value, prune: bool) -> Result<Value, OpError> {
    if operation_in_flight(app) {
        return Err(OpError::Precondition(OPERATION_IN_PROGRESS.to_owned()));
    }
    let mut sync = json!({"prune": prune});
    if let Some(options) = sync_policy(app, "syncOptions") {
        sync["syncOptions"] = options.clone();
    }
    let mut operation = json!({
        "initiatedBy": {"username": SYNC_USER},
        "sync": sync,
    });
    if let Some(retry) = sync_policy(app, "retry") {
        operation["retry"] = retry.clone();
    }
    Ok(pin(json!({"operation": operation}), app))
}

/// The annotation `key` of `obj`.
fn annotation<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.pointer("/metadata/annotations")?.get(key)?.as_str()
}

/// Turn automated sync of an Application off or on.
///
/// Off removes `spec.syncPolicy.automated` and keeps it, as JSON, in
/// [`AUTOMATED_STASH`], unless a stash is already there (turning it off again
/// must not lose the policy). On puts the stash back, or `automated: {}` (Argo
/// CD's defaults: no prune, no self-heal) when there is none, and drops the
/// stash.
#[must_use]
pub fn argocd_autosync_patch(app: &Value, enable: bool) -> Value {
    let stash = annotation(app, AUTOMATED_STASH);
    let patch = if enable {
        let mut automated = stash
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        // Argo CD 3 can keep the policy but switch it off; switch it on.
        let live = app.pointer("/spec/syncPolicy/automated/enabled");
        if live == Some(&json!(false)) && automated.get("enabled") != Some(&json!(true)) {
            automated["enabled"] = Value::Null;
        }
        let mut patch = json!({"spec": {"syncPolicy": {"automated": automated}}});
        if stash.is_some() {
            annotate(&mut patch, AUTOMATED_STASH, Value::Null);
        }
        patch
    } else {
        let mut patch = json!({"spec": {"syncPolicy": {"automated": null}}});
        let live = sync_policy(app, "automated").filter(|a| a.is_object());
        if let (None, Some(live)) = (stash, live) {
            annotate(&mut patch, AUTOMATED_STASH, json!(live.to_string()));
        }
        patch
    };
    pin(patch, app)
}

/// Pause or resume an ApplicationSet. An ApplicationSet has no automated
/// sync to switch off; pausing sets `spec.syncPolicy.applicationsSync` to
/// `create-only` and keeps what it was (JSON, `null` when unset) in
/// [`APPLICATIONS_SYNC_STASH`], unless a stash is already there. Resuming puts
/// it back, or unsets the field when there is no stash.
#[must_use]
pub fn argocd_appset_autosync_patch(appset: &Value, enable: bool) -> Value {
    let stash = annotation(appset, APPLICATIONS_SYNC_STASH);
    let patch = if enable {
        let restored = stash
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(Value::is_string)
            .unwrap_or(Value::Null);
        let mut patch = json!({"spec": {"syncPolicy": {"applicationsSync": restored}}});
        if stash.is_some() {
            annotate(&mut patch, APPLICATIONS_SYNC_STASH, Value::Null);
        }
        patch
    } else {
        let mut patch =
            json!({"spec": {"syncPolicy": {"applicationsSync": PAUSED_APPLICATIONS_SYNC}}});
        if stash.is_none() {
            let now = appset
                .pointer("/spec/syncPolicy/applicationsSync")
                .cloned()
                .unwrap_or(Value::Null);
            annotate(&mut patch, APPLICATIONS_SYNC_STASH, json!(now.to_string()));
        }
        patch
    };
    pin(patch, appset)
}

/// `ns/name`, or `name` for a cluster-scoped object.
fn label(ns: Option<&str>, name: &str) -> String {
    match ns.filter(|n| !n.is_empty()) {
        Some(ns) => format!("{ns}/{name}"),
        None => name.to_owned(),
    }
}

/// Send one merge patch.
async fn send(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    patch: Value,
) -> Result<(), OpError> {
    api_for(client, gvr, ns)
        .patch(name, &PatchParams::default(), &Patch::Merge(patch))
        .await
        .map(drop)
        .map_err(|e| OpError::from_kube(e, &format!("{} {}", gvr.resource, label(ns, name))))
}

/// Send the patch `build` makes of `seen` (which it pins to its version). When
/// the object changed meanwhile (`409`), read it again and build once more;
/// a second conflict is reported.
async fn send_pinned(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    seen: &Value,
    build: impl Fn(&Value) -> Result<Value, OpError>,
) -> Result<(), OpError> {
    match send(client, gvr, ns, name, build(seen)?).await {
        Err(OpError::Stale(_)) => {}
        done => return done,
    }
    let fresh = api_for(client, gvr, ns)
        .get(name)
        .await
        .map_err(|e| OpError::from_kube(e, &format!("{} {}", gvr.resource, label(ns, name))))?;
    let fresh = serde_json::to_value(&fresh).map_err(|e| OpError::Api(e.to_string()))?;
    send(client, gvr, ns, name, build(&fresh)?).await
}

/// Ask Flux to reconcile an object now ([`flux_reconcile_patch`]).
pub async fn flux_reconcile(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    force: bool,
) -> OpResult {
    let now = jiff::Timestamp::now().to_string();
    send(client, gvr, ns, name, flux_reconcile_patch(&now, force)).await?;
    let what = if force {
        "force reconcile"
    } else {
        "reconcile"
    };
    Ok(OpOutcome::new(format!(
        "{what} requested: {}",
        label(ns, name)
    )))
}

/// Suspend or resume a Flux object ([`flux_suspend_patch`]).
pub async fn flux_suspend(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    suspend: bool,
) -> OpResult {
    let now = jiff::Timestamp::now().to_string();
    send(
        client,
        gvr,
        ns,
        name,
        flux_suspend_patch(gvr, suspend, &now),
    )
    .await?;
    let done = if suspend { "suspended" } else { "resumed" };
    Ok(OpOutcome::new(format!("{done}: {}", label(ns, name))))
}

/// Refresh an Argo CD Application ([`argocd_refresh_patch`]).
pub async fn argocd_refresh(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    hard: bool,
) -> OpResult {
    send(client, gvr, ns, name, argocd_refresh_patch(hard)).await?;
    let what = if hard { "hard refresh" } else { "refresh" };
    Ok(OpOutcome::new(format!(
        "{what} requested: {}",
        label(ns, name)
    )))
}

/// Sync the Application `seen` ([`argocd_sync_patch`]), as the user saw it
/// when they confirmed; a conflict reads it again and tries once more.
pub async fn argocd_sync(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    seen: &Value,
    prune: bool,
) -> OpResult {
    send_pinned(client, gvr, ns, name, seen, |app| {
        argocd_sync_patch(app, prune)
    })
    .await?;
    let what = if prune { "sync with prune" } else { "sync" };
    Ok(OpOutcome::new(format!(
        "{what} requested: {}",
        label(ns, name)
    )))
}

/// Turn auto-sync of the Application or ApplicationSet `seen` off or on
/// ([`argocd_autosync_patch`], [`argocd_appset_autosync_patch`]).
pub async fn argocd_autosync(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    seen: &Value,
    enable: bool,
) -> OpResult {
    let appset = gvr.resource == "applicationsets";
    send_pinned(client, gvr, ns, name, seen, |obj| {
        Ok(if appset {
            argocd_appset_autosync_patch(obj, enable)
        } else {
            argocd_autosync_patch(obj, enable)
        })
    })
    .await?;
    let state = if enable { "on" } else { "off" };
    Ok(OpOutcome::new(format!(
        "auto-sync {state}: {}",
        label(ns, name)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2027-01-02T10:00:00Z";

    /// What the API server makes of a JSON merge patch (RFC 7386).
    fn merge(target: &mut Value, patch: &Value) {
        let Value::Object(patch) = patch else {
            *target = patch.clone();
            return;
        };
        if !target.is_object() {
            *target = json!({});
        }
        for (key, value) in patch {
            if value.is_null() {
                if let Some(t) = target.as_object_mut() {
                    t.remove(key);
                }
            } else {
                merge(&mut target[key.as_str()], value);
            }
        }
    }

    fn app(extra: &Value) -> Value {
        let mut app = json!({
            "apiVersion": "argoproj.io/v1alpha1",
            "kind": "Application",
            "metadata": {"name": "web", "namespace": "argocd", "resourceVersion": "42"},
            "spec": {"syncPolicy": {}},
        });
        merge(&mut app, extra);
        app
    }

    #[test]
    fn force_at_equals_requested_at() {
        let p = flux_reconcile_patch(NOW, true);
        let a = &p["metadata"]["annotations"];
        assert_eq!(a[FLUX_REQUESTED_AT], NOW);
        assert_eq!(a[FLUX_FORCE_AT], a[FLUX_REQUESTED_AT]);
        let plain = flux_reconcile_patch(NOW, false);
        assert_eq!(plain["metadata"]["annotations"][FLUX_REQUESTED_AT], NOW);
        assert!(
            plain["metadata"]["annotations"]
                .get(FLUX_FORCE_AT)
                .is_none()
        );
    }

    #[test]
    fn suspend_is_the_spec_or_the_operator_annotation() {
        let ks = Gvr::new("kustomize.toolkit.fluxcd.io", "v1", "kustomizations");
        assert_eq!(
            flux_suspend_patch(&ks, true, NOW),
            json!({"spec": {"suspend": true}})
        );
        assert_eq!(
            flux_suspend_patch(&ks, false, NOW),
            json!({"spec": {"suspend": false},
                "metadata": {"annotations": {FLUX_REQUESTED_AT: NOW}}})
        );
        let fi = Gvr::new("fluxcd.controlplane.io", "v1", "fluxinstances");
        assert!(flux_kind(&fi) && flux_kind(&ks));
        assert!(!flux_kind(&Gvr::cronjobs()));
        assert_eq!(
            flux_suspend_patch(&fi, true, NOW),
            json!({"metadata": {"annotations": {FLUX_OPERATOR_RECONCILE: "disabled"}}})
        );
        assert_eq!(
            flux_suspend_patch(&fi, false, NOW),
            json!({"metadata": {"annotations": {
                FLUX_OPERATOR_RECONCILE: "enabled", FLUX_REQUESTED_AT: NOW}}})
        );
    }

    #[test]
    fn refresh_levels() {
        assert_eq!(
            argocd_refresh_patch(false)["metadata"]["annotations"][ARGOCD_REFRESH],
            "normal"
        );
        assert_eq!(
            argocd_refresh_patch(true)["metadata"]["annotations"][ARGOCD_REFRESH],
            "hard"
        );
    }

    #[test]
    fn sync_copies_options_and_retry_and_pins_the_version() {
        let a = app(&json!({"spec": {"syncPolicy": {
            "automated": {"prune": true},
            "syncOptions": ["CreateNamespace=true", "ServerSideApply=true"],
            "retry": {"limit": 3, "backoff": {"duration": "5s"}},
        }}}));
        let p = argocd_sync_patch(&a, false).unwrap();
        assert_eq!(
            p,
            json!({
                "metadata": {"resourceVersion": "42"},
                "operation": {
                    "initiatedBy": {"username": "k9rs"},
                    "sync": {"prune": false,
                        "syncOptions": ["CreateNamespace=true", "ServerSideApply=true"]},
                    "retry": {"limit": 3, "backoff": {"duration": "5s"}},
                },
            })
        );
        // The automated policy's prune does not make a manual sync prune.
        assert_eq!(p["operation"]["sync"]["prune"], false);
        let bare = argocd_sync_patch(&app(&json!({})), true).unwrap();
        assert_eq!(bare["operation"]["sync"], json!({"prune": true}));
        assert!(bare["operation"].get("retry").is_none());
    }

    #[test]
    fn sync_refuses_while_an_operation_is_in_flight() {
        for busy in [
            json!({"operation": {"sync": {}}}),
            json!({"status": {"operationState": {"phase": "Running"}}}),
            json!({"status": {"operationState": {"phase": "Terminating"}}}),
        ] {
            let a = app(&busy);
            assert!(operation_in_flight(&a), "{busy}");
            let err = argocd_sync_patch(&a, false).unwrap_err();
            assert_eq!(err.to_string(), OPERATION_IN_PROGRESS);
        }
        let done = app(&json!({"operation": null,
            "status": {"operationState": {"phase": "Succeeded"}}}));
        assert!(!operation_in_flight(&done));
        assert!(argocd_sync_patch(&done, false).is_ok());
    }

    #[test]
    fn autosync_stash_round_trip() {
        let policy = json!({"prune": true, "selfHeal": true});
        let on = app(&json!({"spec": {"syncPolicy": {"automated": policy}}}));
        let off_patch = argocd_autosync_patch(&on, false);
        assert_eq!(off_patch["spec"]["syncPolicy"]["automated"], Value::Null);
        assert_eq!(off_patch["metadata"]["resourceVersion"], "42");
        let stash = off_patch["metadata"]["annotations"][AUTOMATED_STASH]
            .as_str()
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(stash).unwrap(), policy);

        // The object as the server has it afterwards, then back on.
        let mut off = on.clone();
        merge(&mut off, &off_patch);
        assert!(off.pointer("/spec/syncPolicy/automated").is_none());
        let on_patch = argocd_autosync_patch(&off, true);
        assert_eq!(on_patch["spec"]["syncPolicy"]["automated"], policy);
        assert_eq!(
            on_patch["metadata"]["annotations"][AUTOMATED_STASH],
            Value::Null
        );
        let mut back = off.clone();
        merge(&mut back, &on_patch);
        assert_eq!(back["spec"]["syncPolicy"]["automated"], policy);
        assert!(annotation(&back, AUTOMATED_STASH).is_none());
    }

    #[test]
    fn autosync_on_without_a_stash_uses_defaults() {
        let off = app(&json!({}));
        let p = argocd_autosync_patch(&off, true);
        assert_eq!(p["spec"]["syncPolicy"]["automated"], json!({}));
        assert!(p["metadata"].get("annotations").is_none());
        // Argo CD 3's switch is turned back on.
        let switched_off = app(&json!({"spec": {"syncPolicy": {"automated": {"enabled": false}}}}));
        let p = argocd_autosync_patch(&switched_off, true);
        assert_eq!(
            p["spec"]["syncPolicy"]["automated"],
            json!({"enabled": null})
        );
    }

    #[test]
    fn disabling_again_keeps_the_stash() {
        let saved = r#"{"prune":true}"#;
        let a = app(&json!({
            "metadata": {"annotations": {AUTOMATED_STASH: saved}},
            "spec": {"syncPolicy": {"automated": {"selfHeal": true}}},
        }));
        let p = argocd_autosync_patch(&a, false);
        assert_eq!(p["spec"]["syncPolicy"]["automated"], Value::Null);
        assert!(
            p["metadata"].get("annotations").is_none(),
            "the stash stays as it is: {p}"
        );
    }

    #[test]
    fn appset_pause_round_trip() {
        let set = |extra: &Value| {
            let mut s = json!({"metadata": {"name": "teams", "resourceVersion": "7"}, "spec": {}});
            merge(&mut s, extra);
            s
        };
        // Unset policy: paused, stash says null; resumed, unset again.
        let unset = set(&json!({}));
        let p = argocd_appset_autosync_patch(&unset, false);
        assert_eq!(p["spec"]["syncPolicy"]["applicationsSync"], "create-only");
        assert_eq!(
            p["metadata"]["annotations"][APPLICATIONS_SYNC_STASH],
            "null"
        );
        assert_eq!(p["metadata"]["resourceVersion"], "7");
        let mut paused = unset.clone();
        merge(&mut paused, &p);
        let back = argocd_appset_autosync_patch(&paused, true);
        assert_eq!(back["spec"]["syncPolicy"]["applicationsSync"], Value::Null);
        assert_eq!(
            back["metadata"]["annotations"][APPLICATIONS_SYNC_STASH],
            Value::Null
        );
        // A set policy comes back as it was; pausing twice keeps the stash.
        let sync = set(&json!({"spec": {"syncPolicy": {"applicationsSync": "create-update"}}}));
        let mut paused = sync.clone();
        merge(&mut paused, &argocd_appset_autosync_patch(&sync, false));
        let again = argocd_appset_autosync_patch(&paused, false);
        assert!(again["metadata"].get("annotations").is_none());
        let back = argocd_appset_autosync_patch(&paused, true);
        assert_eq!(
            back["spec"]["syncPolicy"]["applicationsSync"],
            "create-update"
        );
        // No stash: the policy is unset.
        let bare = argocd_appset_autosync_patch(&set(&json!({})), true);
        assert_eq!(bare["spec"]["syncPolicy"]["applicationsSync"], Value::Null);
    }
}
