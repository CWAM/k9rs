//! Autoscalers, events (as objects and as the section of every description).

use k9rs_core::{Related, Timestamp, event_time};
use serde_json::Value;

use super::Cx;
use super::generic::{head, name};
use super::pod::conditions;
use super::writer::*;

/// `component` (and host) that reported an event.
fn source(e: &Value) -> String {
    let component = or(e, "/source/component", str_at(e, "/reportingComponent"));
    let component = or(e, "/reportingController", &component);
    match str_at(e, "/source/host") {
        "" => component,
        host => format!("{component}, {host}"),
    }
}

fn message(e: &Value) -> String {
    or(e, "/message", str_at(e, "/note")).trim().to_owned()
}

/// kubectl's `3m (x42 over 2h)`.
fn event_age(e: &Value, now: Timestamp) -> String {
    let last = age(now, event_time(e));
    let count = e
        .pointer("/series/count")
        .or_else(|| e.get("count"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let first = ["/firstTimestamp", "/eventTime"]
        .iter()
        .find_map(|p| str_at(e, p).parse().ok());
    if count > 1 {
        format!("{last} (x{count} over {})", age(now, first))
    } else {
        last
    }
}

pub(super) fn events(related: &Related, now: Timestamp, out: &mut Out) {
    if let Some(error) = &related.events_error {
        out.field(0, "Events", format!("<unavailable: {error}>"));
        return;
    }
    if related.events.is_empty() {
        out.field(0, "Events", NONE);
        return;
    }
    let rows: Vec<Vec<String>> = related
        .events
        .iter()
        .map(|e| {
            vec![
                str_at(e, "/type").to_owned(),
                str_at(e, "/reason").to_owned(),
                event_age(e, now),
                source(e),
                message(e),
            ]
        })
        .collect();
    out.header(0, "Events:");
    out.table(1, &["Type", "Reason", "Age", "From", "Message"], &rows);
}

pub(super) fn event(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    head(cx, out);
    out.field(0, "Type", str_at(o, "/type"));
    out.field(0, "Reason", str_at(o, "/reason"));
    out.field(0, "Message", message(o));
    out.field(0, "Source", source(o));
    out.field(0, "Count", or(o, "/count", "1"));
    out.opt(0, "First Seen", &time_at(o, "/firstTimestamp"));
    if let Some(last) = event_time(o) {
        out.field(0, "Last Seen", time(&last.to_string()));
    }
    out.opt(0, "Action", str_at(o, "/action"));
    let involved = o.get("involvedObject").or_else(|| o.get("regarding"));
    if let Some(involved) = involved {
        out.header(0, "Involved Object:");
        for (k, v) in sorted(Some(involved)) {
            out.field(1, &label(k), scalar(v));
        }
    }
}

/// `type`, `name` and the current and target value of one autoscaling metric.
fn metric(spec: &Value, current: &[Value]) -> (String, String) {
    let kind = field_str(spec, "type");
    let key = match kind {
        "Resource" => "resource",
        "ContainerResource" => "containerResource",
        "Pods" => "pods",
        "Object" => "object",
        "External" => "external",
        _ => return (kind.to_owned(), "<unknown>".to_owned()),
    };
    let source = spec.get(key).unwrap_or(&Value::Null);
    let name = or(source, "/name", str_at(source, "/metric/name"));
    let now = current.iter().find_map(|c| {
        let c = c.get(key)?;
        let same = or(c, "/name", str_at(c, "/metric/name")) == name;
        same.then(|| c.get("current"))?
    });
    let target = source.get("target").unwrap_or(&Value::Null);
    let value = |v: Option<&Value>| {
        let v = v.unwrap_or(&Value::Null);
        match (
            at(v, "/averageUtilization"),
            at(v, "/averageValue").or_else(|| at(v, "/value")),
        ) {
            (Some(percent), Some(amount)) => format!("{percent}% ({amount})"),
            (Some(percent), None) => format!("{percent}%"),
            (None, Some(amount)) => amount,
            (None, None) => "<unknown>".to_owned(),
        }
    };
    (
        format!("{kind} {name} on pods"),
        format!("{} / {}", value(now), value(Some(target))),
    )
}

pub(super) fn autoscaler(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    name(cx, out);
    super::generic::labels(cx, out);
    super::generic::annotations(0, o.get("metadata"), out);
    out.field(
        0,
        "CreationTimestamp",
        time_at(o, "/metadata/creationTimestamp"),
    );
    out.field(
        0,
        "Reference",
        format!(
            "{}/{}",
            str_at(o, "/spec/scaleTargetRef/kind"),
            str_at(o, "/spec/scaleTargetRef/name")
        ),
    );
    let current = arr_at(o, "/status/currentMetrics");
    let metrics = arr_at(o, "/spec/metrics");
    if !metrics.is_empty() {
        out.field(0, "Metrics", "( current / target )");
        for m in metrics {
            let (what, values) = metric(m, current);
            out.push_pair(1, &format!("{what}:"), &values);
        }
    }
    // autoscaling/v1 has a single CPU target instead of metrics.
    if let Some(target) = at(o, "/spec/targetCPUUtilizationPercentage") {
        let now = or(o, "/status/currentCPUUtilizationPercentage", "<unknown>");
        out.field(0, "Target CPU utilization", format!("{target}%"));
        out.field(0, "Current CPU utilization", format!("{now}%"));
    }
    out.field(0, "Min replicas", or(o, "/spec/minReplicas", "1"));
    out.field(0, "Max replicas", or(o, "/spec/maxReplicas", "0"));
    out.field(
        0,
        "Pods",
        format!(
            "{} current / {} desired",
            or(o, "/status/currentReplicas", "0"),
            or(o, "/status/desiredReplicas", "0")
        ),
    );
    conditions(o, &[("Reason", "reason"), ("Message", "message")], out);
}
