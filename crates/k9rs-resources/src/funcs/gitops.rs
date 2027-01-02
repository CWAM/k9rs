//! Flux CD and Argo CD custom resources (ADR-0012): the state their actions
//! toggle, and the computed cells and health of their tables.
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>, src/columns.rs
//! and src/argocd.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola
//! Milojević: a SUSPENDED column that also reads the Flux Operator's reconcile
//! annotation, and an AUTO-SYNC column for Argo CD. Written anew for k9rs.

use k9rs_core::{CellValue, Health};
use serde_json::Value;

use super::cluster::condition;
use super::util::{arr_at, bool_at, field_str, str_at, text};
use super::{CellFn, Ctx, HealthFn, HealthReport};

/// The annotation through which the Flux Operator's own kinds pause
/// (`disabled`) instead of `spec.suspend`.
const OPERATOR_RECONCILE: &str = "fluxcd.controlplane.io/reconcile";

/// The `applicationsSync` policy that stands for a paused ApplicationSet: it
/// creates Applications but never changes or deletes them.
pub const APPSET_PAUSED_POLICY: &str = "create-only";

/// Is reconciliation of this Flux object paused, by `spec.suspend` or, for
/// the Flux Operator's kinds, by its reconcile annotation?
#[must_use]
pub fn flux_suspended(obj: &Value) -> bool {
    bool_at(obj, "/spec/suspend")
        || obj
            .pointer("/metadata/annotations")
            .and_then(|a| a.get(OPERATOR_RECONCILE))
            .and_then(Value::as_str)
            == Some("disabled")
}

/// Does this Argo CD Application sync by itself? Its
/// `spec.syncPolicy.automated` is set and (Argo CD 3) not `enabled: false`.
#[must_use]
pub fn argocd_auto_sync(obj: &Value) -> bool {
    obj.pointer("/spec/syncPolicy/automated")
        .filter(|a| a.is_object())
        .is_some_and(|a| a.get("enabled").and_then(Value::as_bool) != Some(false))
}

/// Is this Argo CD ApplicationSet paused ([`APPSET_PAUSED_POLICY`])?
#[must_use]
pub fn argocd_appset_paused(obj: &Value) -> bool {
    str_at(obj, "/spec/syncPolicy/applicationsSync") == APPSET_PAUSED_POLICY
}

/// `SUSPENDED` of a Flux object.
fn flux_suspended_cell(c: &Ctx<'_>) -> CellValue {
    CellValue::Bool(flux_suspended(c.obj))
}

/// `AUTO-SYNC` of an Argo CD Application.
fn argocd_auto_sync_cell(c: &Ctx<'_>) -> CellValue {
    CellValue::Bool(argocd_auto_sync(c.obj))
}

/// A full Git commit id, shortened as `git log --oneline` does.
fn short_revision(rev: &str) -> &str {
    if rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        &rev[..7]
    } else {
        rev
    }
}

/// `REVISION` of an Argo CD Application: the one it last compared with, or
/// one per source of a multi-source Application.
fn argocd_revision(c: &Ctx<'_>) -> CellValue {
    let one = str_at(c.obj, "/status/sync/revision");
    if !one.is_empty() {
        return text(short_revision(one));
    }
    let many: Vec<&str> = arr_at(c.obj, "/status/sync/revisions")
        .iter()
        .filter_map(Value::as_str)
        .map(short_revision)
        .collect();
    text(many.join(","))
}

/// Health from the `Ready` condition that every Flux controller (and the
/// Flux Operator) keeps: `False` is an error, `Unknown` is in progress.
fn ready_condition(c: &Ctx<'_>) -> HealthReport {
    let Some(ready) = condition(c.obj, "Ready") else {
        // Nothing reported (yet): Alerts of `v1beta3` have no status at all.
        return HealthReport::ok();
    };
    let message = field_str(ready, "message");
    match field_str(ready, "status") {
        "True" => HealthReport::ok(),
        "False" => HealthReport::new(Health::Error, or(message, "not ready")),
        _ => HealthReport::new(Health::Warn, or(message, "reconciling")),
    }
}

fn or(message: &str, fallback: &str) -> String {
    if message.is_empty() {
        fallback.to_owned()
    } else {
        message.to_owned()
    }
}

/// Health of an Argo CD Application: its health status, a failed last
/// operation, and whether it is out of sync.
fn argocd_health(c: &Ctx<'_>) -> HealthReport {
    let obj = c.obj;
    let message = str_at(obj, "/status/health/message");
    let op = str_at(obj, "/status/operationState/phase");
    if matches!(op, "Failed" | "Error") {
        let why = str_at(obj, "/status/operationState/message");
        return HealthReport::new(Health::Error, format!("sync {}: {why}", op.to_lowercase()));
    }
    match str_at(obj, "/status/health/status") {
        "Degraded" => HealthReport::new(Health::Error, or(message, "degraded")),
        "Missing" => HealthReport::new(Health::Error, or(message, "missing")),
        "Progressing" => HealthReport::new(Health::Warn, or(message, "progressing")),
        "Suspended" => HealthReport::new(Health::Warn, or(message, "suspended")),
        "Healthy" if str_at(obj, "/status/sync/status") == "OutOfSync" => {
            HealthReport::new(Health::Warn, "out of sync")
        }
        "Healthy" => HealthReport::ok(),
        _ => HealthReport::new(Health::Unknown, "health not reported"),
    }
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("flux_suspended", flux_suspended_cell),
    ("argocd_auto_sync", argocd_auto_sync_cell),
    ("argocd_revision", argocd_revision),
];

pub(super) const HEALTH_FNS: &[(&str, HealthFn)] = &[
    ("ready_condition", ready_condition),
    ("argocd_health", argocd_health),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::funcs::{cell_fn, health_fn};
    use serde_json::json;

    fn ctx_of<'a>(obj: &'a Value, health: &'a HealthReport) -> Ctx<'a> {
        Ctx {
            obj,
            metrics: None,
            pod_count: None,
            health,
            cells: None,
            resources: None,
        }
    }

    fn cell(name: &str, obj: &Value) -> CellValue {
        let ok = HealthReport::ok();
        cell_fn(name).expect(name)(&ctx_of(obj, &ok))
    }

    fn health(name: &str, obj: &Value) -> HealthReport {
        let ok = HealthReport::ok();
        health_fn(name).expect(name)(&ctx_of(obj, &ok))
    }

    #[test]
    fn suspended_reads_the_spec_or_the_operator_annotation() {
        assert!(flux_suspended(&json!({"spec": {"suspend": true}})));
        assert!(!flux_suspended(&json!({"spec": {"suspend": false}})));
        assert!(!flux_suspended(&json!({"spec": {}})));
        let paused = json!({"metadata": {"annotations": {OPERATOR_RECONCILE: "disabled"}}});
        assert!(flux_suspended(&paused));
        let on = json!({"metadata": {"annotations": {OPERATOR_RECONCILE: "enabled"}}});
        assert_eq!(cell("flux_suspended", &on), CellValue::Bool(false));
    }

    #[test]
    fn auto_sync_is_the_automated_policy_unless_disabled() {
        assert!(argocd_auto_sync(
            &json!({"spec": {"syncPolicy": {"automated": {}}}})
        ));
        assert!(!argocd_auto_sync(
            &json!({"spec": {"syncPolicy": {"automated": null}}})
        ));
        assert!(!argocd_auto_sync(&json!({"spec": {"syncPolicy": {}}})));
        assert!(!argocd_auto_sync(
            &json!({"spec": {"syncPolicy": {"automated": {"enabled": false}}}})
        ));
        assert!(argocd_appset_paused(
            &json!({"spec": {"syncPolicy": {"applicationsSync": "create-only"}}})
        ));
        assert!(!argocd_appset_paused(&json!({"spec": {}})));
    }

    #[test]
    fn revisions_are_shortened_commit_ids() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let one = json!({"status": {"sync": {"revision": sha}}});
        assert_eq!(cell("argocd_revision", &one), text("0123456"));
        let chart = json!({"status": {"sync": {"revision": "1.2.3"}}});
        assert_eq!(cell("argocd_revision", &chart), text("1.2.3"));
        let multi = json!({"status": {"sync": {"revisions": [sha, "4.5.6"]}}});
        assert_eq!(cell("argocd_revision", &multi), text("0123456,4.5.6"));
    }

    #[test]
    fn ready_condition_health() {
        let with = |status: &str, message: &str| {
            json!({"status": {"conditions": [
                {"type": "Reconciling", "status": "True"},
                {"type": "Ready", "status": status, "message": message}]}})
        };
        assert_eq!(
            health("ready_condition", &with("True", "ok")).health,
            Health::Ok
        );
        let failed = health("ready_condition", &with("False", "kustomize build failed"));
        assert_eq!(
            failed,
            HealthReport::new(Health::Error, "kustomize build failed")
        );
        let busy = health("ready_condition", &with("Unknown", ""));
        assert_eq!(busy, HealthReport::new(Health::Warn, "reconciling"));
        assert_eq!(health("ready_condition", &json!({})), HealthReport::ok());
    }

    #[test]
    fn argocd_health_levels() {
        let app = |health: &str, sync: &str| json!({"status": {"health": {"status": health}, "sync": {"status": sync}}});
        assert_eq!(
            health("argocd_health", &app("Healthy", "Synced")).health,
            Health::Ok
        );
        assert_eq!(
            health("argocd_health", &app("Healthy", "OutOfSync")).health,
            Health::Warn
        );
        assert_eq!(
            health("argocd_health", &app("Degraded", "Synced")).health,
            Health::Error
        );
        assert_eq!(
            health("argocd_health", &app("Progressing", "Synced")).health,
            Health::Warn
        );
        let failed = json!({"status": {"health": {"status": "Healthy"},
            "operationState": {"phase": "Failed", "message": "one or more objects failed"}}});
        assert_eq!(
            health("argocd_health", &failed),
            HealthReport::new(Health::Error, "sync failed: one or more objects failed")
        );
        assert_eq!(health("argocd_health", &json!({})).health, Health::Unknown);
    }
}
