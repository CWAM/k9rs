//! Namespaces, events, CRDs, RBAC and service accounts.
//!
//! Ported to Rust, with changes, from k9s (<https://github.com/derailed/k9s>, commit
//! 8aff312), `internal/render/{ns,ev,crd,rob,sa}.go`.
//! Copyright Authors of K9s, Apache-2.0. See `NOTICE` in this crate.

use k9rs_core::{CellValue, Health, event_time};
use serde_json::Value;

use super::util::{NA, arr_at, field_str, i64_at, str_at, text};
use super::{CellFn, Ctx, HealthFn, HealthReport, ts};

fn ns_health(c: &Ctx<'_>) -> HealthReport {
    match str_at(c.obj, "/status/phase") {
        "Active" => HealthReport::ok(),
        "Terminating" => HealthReport::new(Health::Warn, ""),
        _ => HealthReport::new(Health::Error, "namespace not ready"),
    }
}

// ------------------------------------------------------------------ events

fn event_last_seen(c: &Ctx<'_>) -> CellValue {
    event_time(c.obj).map_or(CellValue::Missing, CellValue::Timestamp)
}

fn event_first_seen(c: &Ctx<'_>) -> CellValue {
    [
        "/firstTimestamp",
        "/eventTime",
        "/metadata/creationTimestamp",
    ]
    .iter()
    .find_map(|p| ts(c.obj.pointer(p)))
    .map_or(CellValue::Missing, CellValue::Timestamp)
}

/// `kind/name` of the involved object, kind lower-cased like `kubectl get events`.
fn event_object(c: &Ctx<'_>) -> CellValue {
    let o = c
        .obj
        .get("involvedObject")
        .or_else(|| c.obj.get("regarding"));
    let Some(o) = o else {
        return CellValue::Missing;
    };
    text(format!(
        "{}/{}",
        field_str(o, "kind").to_lowercase(),
        field_str(o, "name")
    ))
}

fn event_subobject(c: &Ctx<'_>) -> CellValue {
    text(str_at(c.obj, "/involvedObject/fieldPath"))
}

fn event_source(c: &Ctx<'_>) -> CellValue {
    let s = str_at(c.obj, "/source/component");
    text(if s.is_empty() {
        str_at(c.obj, "/reportingComponent")
    } else {
        s
    })
}

fn event_message(c: &Ctx<'_>) -> CellValue {
    let m = str_at(c.obj, "/message");
    text(if m.is_empty() {
        str_at(c.obj, "/note")
    } else {
        m
    })
}

fn event_count(c: &Ctx<'_>) -> CellValue {
    let n = i64_at(c.obj, "/count");
    CellValue::Int(if n > 0 {
        n
    } else {
        i64_at(c.obj, "/series/count").max(1)
    })
}

fn event_health(c: &Ctx<'_>) -> HealthReport {
    let ty = str_at(c.obj, "/type");
    if ty.is_empty() || ty == "Normal" {
        HealthReport::ok()
    } else {
        HealthReport::new(Health::Error, format!("event is not normal: {ty}"))
    }
}

// -------------------------------------------------------------------- crds

fn crd_versions(c: &Ctx<'_>) -> CellValue {
    let v: Vec<String> = arr_at(c.obj, "/spec/versions")
        .iter()
        .filter(|v| v.get("served").and_then(Value::as_bool).unwrap_or(false))
        .map(|v| {
            let mut n = field_str(v, "name").to_owned();
            if v.get("deprecated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                n.push('!');
            }
            n
        })
        .collect();
    text(if v.is_empty() {
        NA.to_owned()
    } else {
        v.join(",")
    })
}

fn crd_aliases(c: &Ctx<'_>) -> CellValue {
    let v: Vec<&str> = arr_at(c.obj, "/spec/names/shortNames")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    text(if v.is_empty() {
        NA.to_owned()
    } else {
        v.join(",")
    })
}

fn crd_health(c: &Ctx<'_>) -> HealthReport {
    let vs = arr_at(c.obj, "/spec/versions");
    let name = str_at(c.obj, "/metadata/name");
    if vs.is_empty() {
        return HealthReport::new(
            Health::Error,
            format!("unable to assert CRD servers versions for {name}"),
        );
    }
    let mut msgs = Vec::new();
    let mut served = false;
    for v in vs {
        served |= v.get("served").and_then(Value::as_bool).unwrap_or(false);
        if v.get("deprecated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let w = field_str(v, "deprecationWarning");
            msgs.push(if w.is_empty() {
                format!("{name}[{}] is deprecated", field_str(v, "name"))
            } else {
                w.to_owned()
            });
        }
    }
    if !served {
        msgs.push(format!("CRD {name} is no longer served by the api server"));
        return HealthReport::new(Health::Error, msgs.join(" "));
    }
    if msgs.is_empty() {
        HealthReport::ok()
    } else {
        HealthReport::new(Health::Warn, msgs.join(" "))
    }
}

// -------------------------------------------------------------------- rbac

fn subject_alias(kind: &str) -> String {
    match kind {
        "User" => "User".into(),
        "Group" => "Group".into(),
        "ServiceAccount" => "SvcAcct".into(),
        k => k.to_uppercase(),
    }
}

fn rbac_subject_kind(c: &Ctx<'_>) -> CellValue {
    let ss = arr_at(c.obj, "/subjects");
    text(
        ss.last()
            .map_or_else(|| NA.to_owned(), |s| subject_alias(field_str(s, "kind"))),
    )
}

fn rbac_subjects(c: &Ctx<'_>) -> CellValue {
    let n: Vec<&str> = arr_at(c.obj, "/subjects")
        .iter()
        .map(|s| field_str(s, "name"))
        .collect();
    text(n.join(","))
}

fn sa_secrets(c: &Ctx<'_>) -> CellValue {
    CellValue::Int(i64::try_from(arr_at(c.obj, "/secrets").len()).unwrap_or(i64::MAX))
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("event_last_seen", event_last_seen),
    ("event_first_seen", event_first_seen),
    ("event_object", event_object),
    ("event_subobject", event_subobject),
    ("event_source", event_source),
    ("event_message", event_message),
    ("event_count", event_count),
    ("crd_versions", crd_versions),
    ("crd_aliases", crd_aliases),
    ("rbac_subject_kind", rbac_subject_kind),
    ("rbac_subjects", rbac_subjects),
    ("sa_secrets", sa_secrets),
];

pub(super) const HEALTH_FNS: &[(&str, HealthFn)] = &[
    ("ns_health", ns_health),
    ("event_health", event_health),
    ("crd_health", crd_health),
];
