//! Workloads and scaling: deployments, statefulsets, daemonsets, replicasets,
//! jobs, cronjobs, HPAs, PDBs.
//!
//! Ported to Rust, with changes, from k9s (<https://github.com/derailed/k9s>, commit
//! 8aff312), `internal/render/{dp,sts,ds,rs,job,cronjob,hpa,pdb}.go`.
//! Copyright Authors of K9s, Apache-2.0. See `NOTICE` in this crate.

use k9rs_core::{CellValue, Health, SignedDuration};
use serde_json::Value;

use super::util::{NA, arr_at, field_str, i64_at, str_at, text};
use super::{CellFn, Ctx, HealthFn, HealthReport, ts};

fn desired(c: &Value) -> i64 {
    i64_at(c, "/spec/replicas")
}

fn deployment_ready(c: &Ctx<'_>) -> CellValue {
    text(format!(
        "{}/{}",
        i64_at(c.obj, "/status/availableReplicas"),
        desired(c.obj)
    ))
}

fn sts_ready(c: &Ctx<'_>) -> CellValue {
    text(format!(
        "{}/{}",
        i64_at(c.obj, "/status/readyReplicas"),
        desired(c.obj)
    ))
}

fn sts_service(c: &Ctx<'_>) -> CellValue {
    let s = str_at(c.obj, "/spec/serviceName");
    text(if s.is_empty() { NA } else { s })
}

fn job_completions(c: &Ctx<'_>) -> CellValue {
    let done = i64_at(c.obj, "/status/succeeded");
    if let Some(n) = c.obj.pointer("/spec/completions").and_then(Value::as_i64) {
        return text(format!("{done}/{n}"));
    }
    match c.obj.pointer("/spec/parallelism").and_then(Value::as_i64) {
        Some(p) if p > 1 => text(format!("{done}/1 of {p}")),
        _ => text(format!("{done}/1")),
    }
}

fn job_duration(c: &Ctx<'_>) -> CellValue {
    match (
        ts(c.obj.pointer("/status/startTime")),
        ts(c.obj.pointer("/status/completionTime")),
    ) {
        (Some(s), Some(e)) => CellValue::Duration(SignedDuration::from_secs(
            e.as_second().saturating_sub(s.as_second()),
        )),
        _ => CellValue::Missing,
    }
}

/// Job container names or images, at most two shown (`maxShow` in k9s).
fn job_field(c: &Ctx<'_>, key: &str) -> CellValue {
    let mut v = super::util::container_field(c.obj, key);
    if v.len() > 2 {
        let extra = v.len() - 2;
        v.truncate(2);
        v.push(format!("(+{extra})..."));
    }
    text(v.join(","))
}

fn job_containers(c: &Ctx<'_>) -> CellValue {
    job_field(c, "name")
}

fn job_images(c: &Ctx<'_>) -> CellValue {
    job_field(c, "image")
}

fn cronjob_active(c: &Ctx<'_>) -> CellValue {
    CellValue::Int(i64::try_from(arr_at(c.obj, "/status/active").len()).unwrap_or(i64::MAX))
}

fn int_or_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => NA.to_owned(),
    }
}

fn pdb_min_available(c: &Ctx<'_>) -> CellValue {
    text(int_or_str(c.obj.pointer("/spec/minAvailable")))
}

fn pdb_max_unavailable(c: &Ctx<'_>) -> CellValue {
    text(int_or_str(c.obj.pointer("/spec/maxUnavailable")))
}

fn hpa_reference(c: &Ctx<'_>) -> CellValue {
    text(format!(
        "{}/{}",
        str_at(c.obj, "/spec/scaleTargetRef/kind"),
        str_at(c.obj, "/spec/scaleTargetRef/name")
    ))
}

fn hpa_targets(c: &Ctx<'_>) -> CellValue {
    let current = arr_at(c.obj, "/status/currentMetrics");
    let parts: Vec<String> = arr_at(c.obj, "/spec/metrics")
        .iter()
        .map(|m| {
            let ty = field_str(m, "type");
            if ty != "Resource" {
                return "<unknown>".to_owned();
            }
            let name = str_at(m, "/resource/name");
            let (tgt, field) = if let Some(u) = m.pointer("/resource/target/averageUtilization") {
                (format!("{u}%"), "averageUtilization")
            } else {
                (
                    str_at(m, "/resource/target/averageValue").to_owned(),
                    "averageValue",
                )
            };
            let cur = current
                .iter()
                .find(|cm| {
                    field_str(cm, "type") == "Resource" && str_at(cm, "/resource/name") == name
                })
                .and_then(|cm| cm.pointer(&format!("/resource/current/{field}")))
                .map(|v| match (field, v) {
                    ("averageUtilization", v) => format!("{v}%"),
                    (_, v) => v.as_str().unwrap_or("").to_owned(),
                })
                .unwrap_or_else(|| "<unknown>".to_owned());
            format!("{cur}/{tgt}")
        })
        .collect();
    text(if parts.is_empty() {
        "<unknown>".to_owned()
    } else {
        parts.join(",")
    })
}

// ------------------------------------------------------------------ health

fn err(msg: String) -> HealthReport {
    HealthReport::new(Health::Error, msg)
}

fn deployment_health(c: &Ctx<'_>) -> HealthReport {
    let (d, cur, avail) = (
        desired(c.obj),
        i64_at(c.obj, "/status/replicas"),
        i64_at(c.obj, "/status/availableReplicas"),
    );
    if cur != avail {
        return err(format!("desiring {cur} replicas got {avail} available"));
    }
    if d != avail {
        return err(format!("want {d} replicas got {avail} available"));
    }
    HealthReport::ok()
}

fn sts_health(c: &Ctx<'_>) -> HealthReport {
    let (d, cur, ready) = (
        desired(c.obj),
        i64_at(c.obj, "/status/replicas"),
        i64_at(c.obj, "/status/readyReplicas"),
    );
    if cur != ready {
        return err(format!("desired {cur} replicas got {ready} available"));
    }
    if d != ready {
        return err(format!("want {d} replicas got {ready} available"));
    }
    HealthReport::ok()
}

fn ds_health(c: &Ctx<'_>) -> HealthReport {
    let (d, r) = (
        i64_at(c.obj, "/status/desiredNumberScheduled"),
        i64_at(c.obj, "/status/numberReady"),
    );
    if d != r {
        return err(format!("desiring {d} replicas but {r} ready"));
    }
    HealthReport::ok()
}

fn rs_health(c: &Ctx<'_>) -> HealthReport {
    let (cur, ready, want) = (
        i64_at(c.obj, "/status/replicas"),
        i64_at(c.obj, "/status/readyReplicas"),
        desired(c.obj),
    );
    if cur != ready {
        return err(if cur == 0 {
            format!("did not phase down correctly expecting 0 replicas but got {ready}")
        } else {
            format!("mismatch desired({cur}) vs ready({ready})")
        });
    }
    if ready < want {
        return err(format!("want {want} replicas got {ready} ready"));
    }
    HealthReport::ok()
}

fn job_health(c: &Ctx<'_>) -> HealthReport {
    let want = c
        .obj
        .pointer("/spec/completions")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    let (ok, failed) = (
        i64_at(c.obj, "/status/succeeded"),
        i64_at(c.obj, "/status/failed"),
    );
    if ok < want && failed > 0 {
        return err(format!("{failed} pods failed"));
    }
    if ok >= want && c.obj.pointer("/status/completionTime").is_some() {
        return HealthReport::new(Health::Completed, "");
    }
    HealthReport::ok()
}

fn hpa_health(c: &Ctx<'_>) -> HealthReport {
    let max = i64_at(c.obj, "/spec/maxReplicas");
    let cur = i64_at(c.obj, "/status/currentReplicas");
    if max > 0 && cur >= max {
        return HealthReport::new(Health::Error, format!("at max replicas ({cur}/{max})"));
    }
    HealthReport::ok()
}

fn pdb_health(c: &Ctx<'_>) -> HealthReport {
    let (want, have) = (
        i64_at(c.obj, "/status/desiredHealthy"),
        i64_at(c.obj, "/status/currentHealthy"),
    );
    if want > have {
        return err(format!("expected {want} but got {have}"));
    }
    HealthReport::ok()
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("deployment_ready", deployment_ready),
    ("sts_ready", sts_ready),
    ("sts_service", sts_service),
    ("job_completions", job_completions),
    ("job_duration", job_duration),
    ("job_containers", job_containers),
    ("job_images", job_images),
    ("cronjob_active", cronjob_active),
    ("pdb_min_available", pdb_min_available),
    ("pdb_max_unavailable", pdb_max_unavailable),
    ("hpa_reference", hpa_reference),
    ("hpa_targets", hpa_targets),
];

pub(super) const HEALTH_FNS: &[(&str, HealthFn)] = &[
    ("deployment_health", deployment_health),
    ("sts_health", sts_health),
    ("ds_health", ds_health),
    ("rs_health", rs_health),
    ("job_health", job_health),
    ("hpa_health", hpa_health),
    ("pdb_health", pdb_health),
];
