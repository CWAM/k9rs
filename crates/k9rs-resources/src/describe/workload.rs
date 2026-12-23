//! Deployments, replica sets, stateful sets, daemon sets, jobs and cron jobs.

use serde_json::Value;

use super::Cx;
use super::generic::{annotations, controlled_by, head, labels, name};
use super::pod::{conditions, template};
use super::writer::*;
use crate::funcs::util::selector_str;

fn selector(cx: &Cx<'_>, ptr: &str, out: &mut Out) {
    let sel = cx.obj.pointer(ptr).map(selector_str).unwrap_or_default();
    out.field(
        0,
        "Selector",
        if sel.is_empty() { NONE } else { sel.as_str() },
    );
}

fn created(cx: &Cx<'_>, out: &mut Out) {
    out.field(
        0,
        "CreationTimestamp",
        time_at(cx.obj, "/metadata/creationTimestamp"),
    );
}

/// Name, namespace, (creation time), selector, labels, annotations.
fn workload_head(cx: &Cx<'_>, with_created: bool, out: &mut Out) {
    name(cx, out);
    if with_created {
        created(cx, out);
    }
    selector(cx, "/spec/selector", out);
    labels(cx, out);
    annotations(0, cx.obj.get("metadata"), out);
}

fn pod_template(cx: &Cx<'_>, out: &mut Out) {
    template(cx.obj.pointer("/spec/template"), out);
}

const DEPLOYMENT_CONDITIONS: [(&str, &str); 1] = [("Reason", "reason")];

pub(super) fn deployment(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    name(cx, out);
    created(cx, out);
    labels(cx, out);
    annotations(0, o.get("metadata"), out);
    selector(cx, "/spec/selector", out);
    let n = |p: &str| or(o, p, "0");
    out.field(
        0,
        "Replicas",
        format!(
            "{} desired | {} updated | {} total | {} available | {} unavailable",
            n("/spec/replicas"),
            n("/status/updatedReplicas"),
            n("/status/replicas"),
            n("/status/availableReplicas"),
            n("/status/unavailableReplicas"),
        ),
    );
    let strategy = or(o, "/spec/strategy/type", "RollingUpdate");
    out.field(0, "StrategyType", &strategy);
    out.field(0, "MinReadySeconds", n("/spec/minReadySeconds"));
    if strategy == "RollingUpdate" {
        out.field(
            0,
            "RollingUpdateStrategy",
            format!(
                "{} max unavailable, {} max surge",
                or(o, "/spec/strategy/rollingUpdate/maxUnavailable", "25%"),
                or(o, "/spec/strategy/rollingUpdate/maxSurge", "25%"),
            ),
        );
    }
    pod_template(cx, out);
    conditions(o, &DEPLOYMENT_CONDITIONS, out);
}

pub(super) fn replica_set(cx: &Cx<'_>, out: &mut Out) {
    workload_head(cx, false, out);
    controlled_by(cx, out);
    let replicas = format!(
        "{} current / {} desired",
        or(cx.obj, "/status/replicas", "0"),
        or(cx.obj, "/spec/replicas", "0")
    );
    out.field(0, "Replicas", replicas);
    out.field(0, "Ready", or(cx.obj, "/status/readyReplicas", "0"));
    pod_template(cx, out);
    conditions(cx.obj, &DEPLOYMENT_CONDITIONS, out);
}

pub(super) fn stateful_set(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    workload_head(cx, true, out);
    let replicas = format!(
        "{} desired | {} total",
        or(o, "/spec/replicas", "0"),
        or(o, "/status/replicas", "0")
    );
    out.field(0, "Replicas", replicas);
    out.field(0, "Ready", or(o, "/status/readyReplicas", "0"));
    out.opt(0, "Service Name", str_at(o, "/spec/serviceName"));
    out.field(
        0,
        "Update Strategy",
        or(o, "/spec/updateStrategy/type", "RollingUpdate"),
    );
    if let Some(p) = at(o, "/spec/updateStrategy/rollingUpdate/partition") {
        out.field(1, "Partition", p);
    }
    pod_template(cx, out);
    let claims = arr_at(o, "/spec/volumeClaimTemplates");
    if claims.is_empty() {
        out.field(0, "Volume Claims", NONE);
    } else {
        out.header(0, "Volume Claims:");
        for c in claims {
            out.field(1, "Name", str_at(c, "/metadata/name"));
            out.field(1, "StorageClass", str_at(c, "/spec/storageClassName"));
            out.field(1, "Capacity", str_at(c, "/spec/resources/requests/storage"));
            out.field(
                1,
                "Access Modes",
                format!("[{}]", joined(c, "/spec/accessModes", " ")),
            );
        }
    }
    conditions(o, &DEPLOYMENT_CONDITIONS, out);
}

pub(super) fn daemon_set(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    name(cx, out);
    selector(cx, "/spec/selector", out);
    out.map(
        0,
        "Node-Selector",
        o.pointer("/spec/template/spec/nodeSelector"),
        "=",
    );
    labels(cx, out);
    annotations(0, o.get("metadata"), out);
    for (key, field) in [
        (
            "Desired Number of Nodes Scheduled",
            "desiredNumberScheduled",
        ),
        (
            "Current Number of Nodes Scheduled",
            "currentNumberScheduled",
        ),
        ("Number of Nodes Ready", "numberReady"),
        (
            "Number of Nodes Scheduled with Up-to-date Pods",
            "updatedNumberScheduled",
        ),
        (
            "Number of Nodes Scheduled with Available Pods",
            "numberAvailable",
        ),
        ("Number of Nodes Misscheduled", "numberMisscheduled"),
    ] {
        out.field(0, key, or(o, &format!("/status/{field}"), "0"));
    }
    pod_template(cx, out);
    conditions(o, &DEPLOYMENT_CONDITIONS, out);
}

pub(super) fn job(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    workload_head(cx, false, out);
    controlled_by(cx, out);
    out.field(0, "Parallelism", or(o, "/spec/parallelism", "1"));
    out.field(0, "Completions", or(o, "/spec/completions", "<unset>"));
    out.field(
        0,
        "Completion Mode",
        or(o, "/spec/completionMode", "NonIndexed"),
    );
    out.field(0, "Backoff Limit", or(o, "/spec/backoffLimit", "6"));
    out.opt(0, "Suspend", &or(o, "/spec/suspend", ""));
    out.opt(0, "Start Time", &time_at(o, "/status/startTime"));
    out.opt(0, "Completed At", &time_at(o, "/status/completionTime"));
    let t = |p: &str| str_at(o, p).parse::<k9rs_core::Timestamp>().ok();
    if let (Some(start), Some(end)) = (t("/status/startTime"), t("/status/completionTime")) {
        out.field(0, "Duration", age(end, Some(start)));
    }
    let pods = format!(
        "{} Active ({} Ready) / {} Succeeded / {} Failed",
        or(o, "/status/active", "0"),
        or(o, "/status/ready", "0"),
        or(o, "/status/succeeded", "0"),
        or(o, "/status/failed", "0"),
    );
    out.field(0, "Pods Statuses", pods);
    pod_template(cx, out);
    conditions(o, &DEPLOYMENT_CONDITIONS, out);
}

pub(super) fn cron_job(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    head(cx, out);
    for (key, ptr, default) in [
        ("Schedule", "/spec/schedule", NONE),
        ("Time Zone", "/spec/timeZone", "<unset>"),
        ("Concurrency Policy", "/spec/concurrencyPolicy", "Allow"),
        ("Suspend", "/spec/suspend", "false"),
        (
            "Successful Job History Limit",
            "/spec/successfulJobsHistoryLimit",
            "3",
        ),
        (
            "Failed Job History Limit",
            "/spec/failedJobsHistoryLimit",
            "1",
        ),
        (
            "Starting Deadline Seconds",
            "/spec/startingDeadlineSeconds",
            "<unset>",
        ),
        (
            "Parallelism",
            "/spec/jobTemplate/spec/parallelism",
            "<unset>",
        ),
        (
            "Completions",
            "/spec/jobTemplate/spec/completions",
            "<unset>",
        ),
    ] {
        out.field(0, key, or(o, ptr, default));
    }
    template(o.pointer("/spec/jobTemplate/spec/template"), out);
    let last = time_at(o, "/status/lastScheduleTime");
    out.field(
        0,
        "Last Schedule Time",
        if last.is_empty() {
            "<unset>"
        } else {
            last.as_str()
        },
    );
    let active: Vec<String> = arr_at(o, "/status/active")
        .iter()
        .map(|a: &Value| field_str(a, "name").to_owned())
        .collect();
    out.list(0, "Active Jobs", &active);
}
