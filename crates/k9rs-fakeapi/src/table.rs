//! `meta.k8s.io/v1 Table` rendering with kubectl-like printer columns.

use serde_json::{Value, json};

use crate::registry::Res;

/// Human-readable age like kubectl (`45s`, `3m12s`, `5h`, `12d`).
pub fn age(ts: &str) -> String {
    let Ok(t) = ts.parse::<jiff::Timestamp>() else {
        return "<unknown>".into();
    };
    let secs = (jiff::Timestamp::now().as_second() - t.as_second()).max(0);
    match secs {
        0..120 => format!("{secs}s"),
        120..600 => format!("{}m{}s", secs / 60, secs % 60),
        600..10_800 => format!("{}m", secs / 60),
        10_800..28_800 => format!("{}h{}m", secs / 3600, secs % 3600 / 60),
        28_800..172_800 => format!("{}h", secs / 3600),
        172_800..691_200 => format!("{}d{}h", secs / 86_400, secs % 86_400 / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

type Col = (&'static str, &'static str, i32);

fn name_col() -> Col {
    ("Name", "string", 0)
}
const AGE: Col = ("Age", "string", 0);

/// Columns for `res`.
pub fn columns(res: &Res) -> Vec<Col> {
    let mut c = vec![name_col()];
    match (res.group.as_str(), res.plural.as_str()) {
        ("", "pods") => c.extend([
            ("Ready", "string", 0),
            ("Status", "string", 0),
            ("Restarts", "string", 0),
            AGE,
            ("IP", "string", 1),
            ("Node", "string", 1),
        ]),
        ("", "nodes") => c.extend([
            ("Status", "string", 0),
            ("Roles", "string", 0),
            AGE,
            ("Version", "string", 0),
        ]),
        ("", "namespaces") => c.extend([("Status", "string", 0), AGE]),
        ("", "services") => c.extend([
            ("Type", "string", 0),
            ("Cluster-IP", "string", 0),
            ("External-IP", "string", 0),
            ("Port(s)", "string", 0),
            AGE,
        ]),
        ("", "configmaps" | "secrets") => c.extend([("Data", "integer", 0), AGE]),
        ("", "events") => c.extend([
            ("Last Seen", "string", 0),
            ("Type", "string", 0),
            ("Reason", "string", 0),
            ("Object", "string", 0),
            ("Message", "string", 0),
        ]),
        ("apps", "deployments") => c.extend([
            ("Ready", "string", 0),
            ("Up-to-date", "integer", 0),
            ("Available", "integer", 0),
            AGE,
        ]),
        ("apps", "replicasets") => c.extend([
            ("Desired", "integer", 0),
            ("Current", "integer", 0),
            ("Ready", "integer", 0),
            AGE,
        ]),
        ("batch", "jobs") => c.extend([("Status", "string", 0), ("Completions", "string", 0), AGE]),
        ("batch", "cronjobs") => c.extend([
            ("Schedule", "string", 0),
            ("Suspend", "boolean", 0),
            ("Active", "integer", 0),
            ("Last Schedule", "string", 0),
            AGE,
        ]),
        _ => c.push(AGE),
    }
    c
}

fn s(v: &Value, p: &str) -> String {
    v.pointer(p)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}
fn n(v: &Value, p: &str) -> i64 {
    v.pointer(p).and_then(Value::as_i64).unwrap_or(0)
}

/// kubectl's pod STATUS column logic.
pub fn pod_status(pod: &Value) -> String {
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        return "Terminating".into();
    }
    let statuses = |k: &str| {
        pod.pointer(&format!("/status/{k}"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut reason = s(pod, "/status/reason");
    if reason.is_empty() {
        reason = s(pod, "/status/phase");
    }
    for cs in statuses("containerStatuses").iter().rev() {
        if let Some(r) = cs.pointer("/state/waiting/reason").and_then(Value::as_str) {
            return r.into();
        }
        if let Some(r) = cs
            .pointer("/state/terminated/reason")
            .and_then(Value::as_str)
        {
            reason = r.into();
        }
    }
    reason
}

#[allow(clippy::too_many_lines)] // one flat arm per kind
fn cells(res: &Res, o: &Value) -> Vec<Value> {
    let name = s(o, "/metadata/name");
    let age_c = json!(age(&s(o, "/metadata/creationTimestamp")));
    match (res.group.as_str(), res.plural.as_str()) {
        ("", "pods") => {
            let cs = o
                .pointer("/status/containerStatuses")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let total = o
                .pointer("/spec/containers")
                .and_then(Value::as_array)
                .map_or(cs.len(), Vec::len);
            let ready = cs
                .iter()
                .filter(|c| c["ready"].as_bool() == Some(true))
                .count();
            let restarts: i64 = cs
                .iter()
                .map(|c| c["restartCount"].as_i64().unwrap_or(0))
                .sum();
            vec![
                json!(name),
                json!(format!("{ready}/{total}")),
                json!(pod_status(o)),
                json!(restarts.to_string()),
                age_c,
                json!(s(o, "/status/podIP")),
                json!(s(o, "/spec/nodeName")),
            ]
        }
        ("", "nodes") => {
            let ready = o
                .pointer("/status/conditions")
                .and_then(Value::as_array)
                .and_then(|c| c.iter().find(|c| c["type"] == "Ready"))
                .is_some_and(|c| c["status"] == "True");
            let roles: Vec<String> = o
                .pointer("/metadata/labels")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, _)| k.strip_prefix("node-role.kubernetes.io/").map(String::from))
                .collect();
            vec![
                json!(name),
                json!(if ready { "Ready" } else { "NotReady" }),
                json!(if roles.is_empty() {
                    "<none>".into()
                } else {
                    roles.join(",")
                }),
                age_c,
                json!(s(o, "/status/nodeInfo/kubeletVersion")),
            ]
        }
        ("", "namespaces") => vec![
            json!(name),
            json!(if s(o, "/status/phase").is_empty() {
                "Active".into()
            } else {
                s(o, "/status/phase")
            }),
            age_c,
        ],
        ("", "services") => {
            let ports: Vec<String> = o
                .pointer("/spec/ports")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|p| format!("{}/{}", p["port"], p["protocol"].as_str().unwrap_or("TCP")))
                .collect();
            vec![
                json!(name),
                json!(s(o, "/spec/type")),
                json!(s(o, "/spec/clusterIP")),
                json!("<none>"),
                json!(if ports.is_empty() {
                    "<none>".into()
                } else {
                    ports.join(",")
                }),
                age_c,
            ]
        }
        ("", "configmaps" | "secrets") => {
            let data = o
                .get("data")
                .and_then(Value::as_object)
                .map_or(0, serde_json::Map::len);
            vec![json!(name), json!(data), age_c]
        }
        ("", "events") => vec![
            json!(age(&s(o, "/lastTimestamp"))),
            json!(s(o, "/type")),
            json!(s(o, "/reason")),
            json!(format!(
                "{}/{}",
                s(o, "/involvedObject/kind").to_lowercase(),
                s(o, "/involvedObject/name")
            )),
            json!(s(o, "/message")),
        ],
        ("apps", "deployments") => vec![
            json!(name),
            json!(format!(
                "{}/{}",
                n(o, "/status/readyReplicas"),
                n(o, "/spec/replicas")
            )),
            json!(n(o, "/status/updatedReplicas")),
            json!(n(o, "/status/availableReplicas")),
            age_c,
        ],
        ("apps", "replicasets") => vec![
            json!(name),
            json!(n(o, "/spec/replicas")),
            json!(n(o, "/status/replicas")),
            json!(n(o, "/status/readyReplicas")),
            age_c,
        ],
        ("batch", "jobs") => {
            let done = n(o, "/status/succeeded");
            let want = n(o, "/spec/completions").max(1);
            let status = if done >= want {
                "Complete"
            } else if n(o, "/status/failed") > 0 {
                "Failed"
            } else {
                "Running"
            };
            vec![
                json!(name),
                json!(status),
                json!(format!("{done}/{want}")),
                age_c,
            ]
        }
        ("batch", "cronjobs") => vec![
            json!(name),
            json!(s(o, "/spec/schedule")),
            json!(
                o.pointer("/spec/suspend")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            ),
            json!(
                o.pointer("/status/active")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            ),
            json!(if s(o, "/status/lastScheduleTime").is_empty() {
                "<none>".into()
            } else {
                age(&s(o, "/status/lastScheduleTime"))
            }),
            age_c,
        ],
        _ => vec![json!(name), age_c],
    }
}

/// The `PartialObjectMetadata` form of an object.
pub fn partial(o: &Value) -> Value {
    json!({
        "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
        "metadata": o.get("metadata").cloned().unwrap_or(Value::Null),
    })
}

/// Build a `Table`. `include` is the `includeObject` parameter (`Metadata` default).
pub fn table(res: &Res, items: &[Value], rv: u64, include: &str) -> Value {
    let defs: Vec<Value> = columns(res)
        .into_iter()
        .map(|(name, ty, prio)| {
            json!({"name": name, "type": ty, "format": if name == "Name" { "name" } else { "" },
                   "description": name, "priority": prio})
        })
        .collect();
    let rows: Vec<Value> = items
        .iter()
        .map(|o| {
            let object = match include {
                "None" => Value::Null,
                "Object" => o.clone(),
                _ => partial(o),
            };
            let mut row = json!({"cells": cells(res, o)});
            if !object.is_null() {
                row["object"] = object;
            }
            row
        })
        .collect();
    json!({
        "kind": "Table", "apiVersion": "meta.k8s.io/v1",
        "metadata": {"resourceVersion": rv.to_string()},
        "columnDefinitions": defs, "rows": rows,
    })
}
