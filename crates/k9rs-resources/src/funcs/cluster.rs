//! Cluster-scoped and control-plane kinds: priority classes, webhooks, quotas,
//! CSI objects, certificate requests, API services and flow control.
//!
//! k9s has no `Header()` for these kinds; it shows the server's Table columns,
//! which mirror `kubectl get`. The functions here produce the cells that a
//! printer column would need a computed value for.

use k9rs_core::{CellValue, Health};
use serde_json::Value;

use super::util::{NA, NONE, arr_at, field_str, str_at, text};
use super::{CellFn, Ctx, HealthFn, HealthReport};

/// The `status` of the first condition whose `type` is `kind`, if any.
fn condition<'a>(obj: &'a Value, kind: &str) -> Option<&'a Value> {
    arr_at(obj, "/status/conditions")
        .iter()
        .find(|c| field_str(c, "type") == kind)
}

/// `True` / `False` / `Unknown` of a condition, `n/a` when it is absent.
fn condition_status(obj: &Value, kind: &str) -> String {
    condition(obj, kind).map_or_else(|| NA.to_owned(), |c| field_str(c, "status").to_owned())
}

// ------------------------------------------------------------ admission

/// `kind/name` of the referenced ingress-class parameters, or `<none>`.
fn ingressclass_parameters(c: &Ctx<'_>) -> CellValue {
    let p = c.obj.pointer("/spec/parameters");
    let Some(p) = p.filter(|p| !p.is_null()) else {
        return text(NONE);
    };
    let scope = field_str(p, "scope");
    let ns = field_str(p, "namespace");
    let mut s = format!(
        "{}.{}/{}",
        field_str(p, "kind"),
        field_str(p, "apiGroup"),
        field_str(p, "name")
    );
    if scope.eq_ignore_ascii_case("namespace") && !ns.is_empty() {
        s = format!("{ns}/{s}");
    }
    text(s)
}

/// `WEBHOOKS`: number of webhooks in a mutating or validating configuration.
fn webhook_count(c: &Ctx<'_>) -> CellValue {
    let n = arr_at(c.obj, "/webhooks").len();
    CellValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

// ---------------------------------------------------------------- quotas

/// One `used/hard` entry per hard limit whose key passes `want`, sorted by key.
fn quota_entries(obj: &Value, want: impl Fn(&str) -> bool) -> String {
    let Some(hard) = obj.pointer("/status/hard").and_then(Value::as_object) else {
        return NONE.to_owned();
    };
    let mut keys: Vec<&String> = hard.keys().filter(|k| want(k)).collect();
    keys.sort();
    let parts: Vec<String> = keys
        .iter()
        .map(|k| {
            let used = obj
                .pointer(&format!(
                    "/status/used/{}",
                    k.replace('~', "~0").replace('/', "~1")
                ))
                .and_then(Value::as_str)
                .unwrap_or("0");
            let hard = hard.get(*k).and_then(Value::as_str).unwrap_or("0");
            format!("{k}: {used}/{hard}")
        })
        .collect();
    if parts.is_empty() {
        NONE.to_owned()
    } else {
        parts.join(", ")
    }
}

/// `REQUEST`: `used/hard` for every hard limit that is not a `limits.*` key.
fn quota_requests(c: &Ctx<'_>) -> CellValue {
    text(quota_entries(c.obj, |k| !k.starts_with("limits.")))
}

/// `LIMIT`: `used/hard` for every `limits.*` hard limit.
fn quota_limits(c: &Ctx<'_>) -> CellValue {
    text(quota_entries(c.obj, |k| k.starts_with("limits.")))
}

// ------------------------------------------------------------------- CSI

/// `ATTACHREQUIRED`-style modes list of a CSI driver, `,`-joined.
fn csi_modes(c: &Ctx<'_>) -> CellValue {
    let modes: Vec<&str> = arr_at(c.obj, "/spec/volumeLifecycleModes")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    text(if modes.is_empty() {
        NONE.to_owned()
    } else {
        modes.join(",")
    })
}

/// `TOKENREQUESTS`: whether the driver asks for service-account tokens.
fn csi_token_requests(c: &Ctx<'_>) -> CellValue {
    CellValue::Bool(!arr_at(c.obj, "/spec/tokenRequests").is_empty())
}

/// `DRIVERS`: number of CSI drivers registered on a node.
fn csinode_drivers(c: &Ctx<'_>) -> CellValue {
    let n = arr_at(c.obj, "/spec/drivers").len();
    CellValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

/// Attached volumes are healthy. An attach error is shown as an error, and an
/// unattached volume without one is a warning (it may still be in progress).
fn volumeattachment_health(c: &Ctx<'_>) -> HealthReport {
    let attached = c
        .obj
        .pointer("/status/attached")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if attached {
        return HealthReport::ok();
    }
    let err = str_at(c.obj, "/status/attachError/message");
    if err.is_empty() {
        HealthReport::new(Health::Warn, "volume is not attached")
    } else {
        HealthReport::new(Health::Error, err)
    }
}

// ---------------------------------------------------- certificate requests

/// `CONDITION`: the last condition type (`Approved`, `Denied`, `Failed`), or `Pending`.
fn csr_condition(c: &Ctx<'_>) -> CellValue {
    let ty = arr_at(c.obj, "/status/conditions")
        .last()
        .map_or("Pending", |c| field_str(c, "type"));
    text(ty)
}

fn csr_health(c: &Ctx<'_>) -> HealthReport {
    match csr_condition(c) {
        CellValue::Text(t) if t == "Denied" || t == "Failed" => {
            HealthReport::new(Health::Error, format!("certificate request {t}"))
        }
        CellValue::Text(t) if t == "Pending" => {
            HealthReport::new(Health::Warn, "certificate request is pending")
        }
        _ => HealthReport::ok(),
    }
}

// ------------------------------------------------------------- controllers

/// `CONTROLLER`: `kind/name` of the owner marked `controller: true`, or `<none>`.
fn controller_ref(c: &Ctx<'_>) -> CellValue {
    let owner = arr_at(c.obj, "/metadata/ownerReferences").iter().find(|o| {
        o.get("controller")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    text(owner.map_or_else(
        || NONE.to_owned(),
        |o| format!("{}/{}", field_str(o, "kind"), field_str(o, "name")),
    ))
}

// ------------------------------------------------------------ API services

/// `SERVICE`: `namespace/name` of the backing service, or `Local`.
fn apiservice_service(c: &Ctx<'_>) -> CellValue {
    let Some(s) = c.obj.pointer("/spec/service").filter(|s| !s.is_null()) else {
        return text("Local");
    };
    text(format!(
        "{}/{}",
        field_str(s, "namespace"),
        field_str(s, "name")
    ))
}

/// `AVAILABLE`: the `Available` condition status.
fn apiservice_available(c: &Ctx<'_>) -> CellValue {
    text(condition_status(c.obj, "Available"))
}

fn apiservice_health(c: &Ctx<'_>) -> HealthReport {
    match condition(c.obj, "Available") {
        Some(cond) if field_str(cond, "status") == "True" => HealthReport::ok(),
        Some(cond) => {
            let msg = field_str(cond, "message");
            HealthReport::new(
                Health::Error,
                if msg.is_empty() {
                    "api service is not available".to_owned()
                } else {
                    msg.to_owned()
                },
            )
        }
        None => HealthReport::new(Health::Unknown, "availability not reported"),
    }
}

// ------------------------------------------------------------ flow control

/// `DISTINGUISHERMETHOD`: the distinguisher type, `<none>` when unset.
fn flowschema_distinguisher(c: &Ctx<'_>) -> CellValue {
    let t = str_at(c.obj, "/spec/distinguisherMethod/type");
    text(if t.is_empty() { NONE } else { t })
}

/// `MISSINGPL`: `True` when the schema's priority level does not exist
/// (the API server sets the `Dangling` condition), `False` otherwise.
fn flowschema_missing_pl(c: &Ctx<'_>) -> CellValue {
    let dangling = condition_status(c.obj, "Dangling") == "True";
    text(if dangling { "True" } else { "False" })
}

fn flowschema_health(c: &Ctx<'_>) -> HealthReport {
    if condition_status(c.obj, "Dangling") == "True" {
        let pl = str_at(c.obj, "/spec/priorityLevelConfiguration/name");
        HealthReport::new(Health::Warn, format!("priority level {pl} is missing"))
    } else {
        HealthReport::ok()
    }
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("ingressclass_parameters", ingressclass_parameters),
    ("webhook_count", webhook_count),
    ("quota_requests", quota_requests),
    ("quota_limits", quota_limits),
    ("csi_modes", csi_modes),
    ("csi_token_requests", csi_token_requests),
    ("csinode_drivers", csinode_drivers),
    ("csr_condition", csr_condition),
    ("controller_ref", controller_ref),
    ("apiservice_service", apiservice_service),
    ("apiservice_available", apiservice_available),
    ("flowschema_distinguisher", flowschema_distinguisher),
    ("flowschema_missing_pl", flowschema_missing_pl),
];

pub(super) const HEALTH_FNS: &[(&str, HealthFn)] = &[
    ("csr_health", csr_health),
    ("volumeattachment_health", volumeattachment_health),
    ("apiservice_health", apiservice_health),
    ("flowschema_health", flowschema_health),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::funcs::{cell_fn, health_fn};
    use serde_json::json;

    fn ctx(obj: &Value) -> Ctx<'_> {
        // Leak-free: the health report is a static default for these helpers.
        static OK: std::sync::OnceLock<HealthReport> = std::sync::OnceLock::new();
        Ctx {
            obj,
            metrics: None,
            pod_count: None,
            health: OK.get_or_init(HealthReport::ok),
            cells: None,
            resources: None,
        }
    }

    fn run(name: &str, obj: &Value) -> CellValue {
        (cell_fn(name).unwrap())(&ctx(obj))
    }

    fn health(name: &str, obj: &Value) -> HealthReport {
        (health_fn(name).unwrap())(&ctx(obj))
    }

    #[test]
    fn ingress_class_parameters() {
        assert_eq!(
            run("ingressclass_parameters", &json!({"spec": {}})),
            CellValue::Text(NONE.into())
        );
        let p = json!({"spec": {"parameters": {
            "apiGroup": "example.io", "kind": "Params", "name": "default",
            "scope": "Namespace", "namespace": "infra"}}});
        assert_eq!(
            run("ingressclass_parameters", &p),
            CellValue::Text("infra/Params.example.io/default".into())
        );
        let cluster = json!({"spec": {"parameters": {
            "apiGroup": "example.io", "kind": "Params", "name": "c"}}});
        assert_eq!(
            run("ingressclass_parameters", &cluster),
            CellValue::Text("Params.example.io/c".into())
        );
    }

    #[test]
    fn webhook_counts() {
        let w = json!({"webhooks": [{"name": "a"}, {"name": "b"}]});
        assert_eq!(run("webhook_count", &w), CellValue::Int(2));
        assert_eq!(run("webhook_count", &json!({})), CellValue::Int(0));
    }

    #[test]
    fn quota_request_and_limit_columns() {
        let q = json!({"status": {
            "hard": {"limits.cpu": "4", "requests.cpu": "2", "requests.memory": "4Gi", "pods": "10"},
            "used": {"requests.cpu": "500m", "limits.cpu": "1", "pods": "3"}}});
        assert_eq!(
            run("quota_requests", &q),
            CellValue::Text("pods: 3/10, requests.cpu: 500m/2, requests.memory: 0/4Gi".into())
        );
        assert_eq!(
            run("quota_limits", &q),
            CellValue::Text("limits.cpu: 1/4".into())
        );
        assert_eq!(
            run("quota_limits", &json!({"status": {}})),
            CellValue::Text(NONE.into())
        );
    }

    #[test]
    fn quota_key_with_slash_is_escaped() {
        let q = json!({"status": {
            "hard": {"count/pods": "5"}, "used": {"count/pods": "2"}}});
        assert_eq!(
            run("quota_requests", &q),
            CellValue::Text("count/pods: 2/5".into())
        );
    }

    #[test]
    fn csi_columns() {
        let d = json!({"spec": {"volumeLifecycleModes": ["Persistent", "Ephemeral"],
            "tokenRequests": [{"audience": "x"}]}});
        assert_eq!(
            run("csi_modes", &d),
            CellValue::Text("Persistent,Ephemeral".into())
        );
        assert_eq!(run("csi_token_requests", &d), CellValue::Bool(true));
        assert_eq!(
            run("csi_modes", &json!({"spec": {}})),
            CellValue::Text(NONE.into())
        );
        assert_eq!(
            run("csi_token_requests", &json!({"spec": {}})),
            CellValue::Bool(false)
        );
        let n = json!({"spec": {"drivers": [{"name": "a"}, {"name": "b"}, {"name": "c"}]}});
        assert_eq!(run("csinode_drivers", &n), CellValue::Int(3));
    }

    #[test]
    fn volume_attachment_health_reports_attach_errors() {
        let ok = json!({"status": {"attached": true}});
        assert_eq!(health("volumeattachment_health", &ok), HealthReport::ok());
        let pending = json!({"status": {"attached": false}});
        let r = health("volumeattachment_health", &pending);
        assert_eq!(r.health, Health::Warn);
        let failed = json!({"status": {"attached": false,
            "attachError": {"message": "node gone"}}});
        let r = health("volumeattachment_health", &failed);
        assert_eq!((r.health, r.message.as_str()), (Health::Error, "node gone"));
    }

    #[test]
    fn csr_condition_and_health() {
        let none = json!({});
        assert_eq!(
            run("csr_condition", &none),
            CellValue::Text("Pending".into())
        );
        assert_eq!(health("csr_health", &none).health, Health::Warn);
        let approved = json!({"status": {"conditions": [{"type": "Approved"}]}});
        assert_eq!(
            run("csr_condition", &approved),
            CellValue::Text("Approved".into())
        );
        assert_eq!(health("csr_health", &approved).health, Health::Ok);
        let denied = json!({"status": {"conditions": [{"type": "Denied"}]}});
        let r = health("csr_health", &denied);
        assert_eq!(
            (r.health, r.message.as_str()),
            (Health::Error, "certificate request Denied")
        );
    }

    #[test]
    fn controller_reference() {
        let o = json!({"metadata": {"ownerReferences": [
            {"kind": "Other", "name": "x"},
            {"kind": "DaemonSet", "name": "agent", "controller": true}]}});
        assert_eq!(
            run("controller_ref", &o),
            CellValue::Text("DaemonSet/agent".into())
        );
        assert_eq!(
            run("controller_ref", &json!({"metadata": {}})),
            CellValue::Text(NONE.into())
        );
    }

    #[test]
    fn api_service_columns_and_health() {
        let remote = json!({"spec": {"service": {"namespace": "kube-system", "name": "metrics"}},
            "status": {"conditions": [{"type": "Available", "status": "False",
                "message": "endpoints not found"}]}});
        assert_eq!(
            run("apiservice_service", &remote),
            CellValue::Text("kube-system/metrics".into())
        );
        assert_eq!(
            run("apiservice_available", &remote),
            CellValue::Text("False".into())
        );
        let r = health("apiservice_health", &remote);
        assert_eq!(
            (r.health, r.message.as_str()),
            (Health::Error, "endpoints not found")
        );

        let local = json!({"spec": {}, "status": {"conditions": [{"type": "Available", "status": "True"}]}});
        assert_eq!(
            run("apiservice_service", &local),
            CellValue::Text("Local".into())
        );
        assert_eq!(health("apiservice_health", &local), HealthReport::ok());
        assert_eq!(
            run("apiservice_available", &json!({})),
            CellValue::Text(NA.into())
        );
        assert_eq!(
            health("apiservice_health", &json!({})).health,
            Health::Unknown
        );
    }

    #[test]
    fn flow_schema_columns_and_health() {
        let fs = json!({"spec": {"priorityLevelConfiguration": {"name": "global-default"}},
            "status": {"conditions": [{"type": "Dangling", "status": "True"}]}});
        assert_eq!(
            run("flowschema_missing_pl", &fs),
            CellValue::Text("True".into())
        );
        let r = health("flowschema_health", &fs);
        assert_eq!(r.health, Health::Warn);
        assert_eq!(r.message, "priority level global-default is missing");
        assert_eq!(
            run("flowschema_missing_pl", &json!({})),
            CellValue::Text("False".into())
        );
        assert_eq!(
            run("flowschema_distinguisher", &json!({"spec": {}})),
            CellValue::Text(NONE.into())
        );
        let d = json!({"spec": {"distinguisherMethod": {"type": "ByUser"}}});
        assert_eq!(
            run("flowschema_distinguisher", &d),
            CellValue::Text("ByUser".into())
        );
    }
}
