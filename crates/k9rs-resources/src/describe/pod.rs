//! Pods, and the pod templates of the workloads.

use serde_json::Value;

use super::Cx;
use super::generic::{annotations, controlled_by, labels, name};
use super::writer::*;

pub(super) fn pod(cx: &Cx<'_>, out: &mut Out) {
    let (obj, spec) = (cx.obj, cx.obj.get("spec").unwrap_or(&Value::Null));
    name(cx, out);
    out.field(0, "Priority", or(spec, "/priority", "0"));
    out.opt(0, "Priority Class Name", str_at(spec, "/priorityClassName"));
    out.opt(0, "Runtime Class Name", str_at(spec, "/runtimeClassName"));
    out.field(0, "Service Account", or(spec, "/serviceAccountName", NONE));
    let node = str_at(spec, "/nodeName");
    out.field(
        0,
        "Node",
        match (node, str_at(obj, "/status/hostIP")) {
            ("", _) => NONE.to_owned(),
            (n, "") => n.to_owned(),
            (n, ip) => format!("{n}/{ip}"),
        },
    );
    if let Some(start) = at(obj, "/status/startTime") {
        out.field(0, "Start Time", time(&start));
    }
    labels(cx, out);
    annotations(0, obj.get("metadata"), out);
    if let Some(deleted) = at(obj, "/metadata/deletionTimestamp") {
        let since = age(cx.now, deleted.parse().ok());
        out.field(0, "Status", format!("Terminating (lasts {since})"));
        let grace = or(obj, "/metadata/deletionGracePeriodSeconds", "0");
        out.field(0, "Termination Grace Period", format!("{grace}s"));
    } else {
        out.field(0, "Status", str_at(obj, "/status/phase"));
    }
    out.opt(0, "Reason", str_at(obj, "/status/reason"));
    out.opt(0, "Message", str_at(obj, "/status/message"));
    out.field(0, "IP", str_at(obj, "/status/podIP"));
    let ips: Vec<&str> = arr_at(obj, "/status/podIPs")
        .iter()
        .map(|i| field_str(i, "ip"))
        .collect();
    if !ips.is_empty() {
        out.header(0, "IPs:");
        for ip in ips {
            out.field(1, "IP", ip);
        }
    }
    controlled_by(cx, out);
    out.opt(
        0,
        "Nominated Node",
        str_at(obj, "/status/nominatedNodeName"),
    );
    let status = obj.get("status");
    containers(0, spec, status, out);
    conditions(obj, &[], out);
    volumes(0, spec, out);
    out.field(0, "QoS Class", or(obj, "/status/qosClass", NONE));
    out.map(0, "Node-Selectors", spec.get("nodeSelector"), "=");
    tolerations(0, spec, out);
}

/// `Pod Template:` of a workload, given its `template` object.
pub(super) fn template(template: Option<&Value>, out: &mut Out) {
    let Some(template) = template else { return };
    let spec = template.get("spec").unwrap_or(&Value::Null);
    let meta = template.get("metadata");
    out.header(0, "Pod Template:");
    out.map(1, "Labels", meta.and_then(|m| m.get("labels")), "=");
    if meta.and_then(|m| m.get("annotations")).is_some() {
        annotations(1, meta, out);
    }
    out.opt(1, "Service Account", str_at(spec, "/serviceAccountName"));
    containers(1, spec, None, out);
    volumes(1, spec, out);
    out.opt(1, "Priority Class Name", str_at(spec, "/priorityClassName"));
    out.map(1, "Node-Selectors", spec.get("nodeSelector"), "=");
    tolerations(1, spec, out);
}

/// The `Conditions:` table; `extra` are `(header, field)` columns after `Status`.
pub(super) fn conditions(obj: &Value, extra: &[(&str, &str)], out: &mut Out) {
    let conditions = arr_at(obj, "/status/conditions");
    if conditions.is_empty() {
        return;
    }
    let mut headers = vec!["Type", "Status"];
    headers.extend(extra.iter().map(|(h, _)| *h));
    let rows: Vec<Vec<String>> = conditions
        .iter()
        .map(|c| {
            ["type", "status"]
                .into_iter()
                .chain(extra.iter().map(|(_, f)| *f))
                .map(|f| {
                    let v = field_str(c, f);
                    if f.ends_with("Time") {
                        time(v)
                    } else {
                        v.to_owned()
                    }
                })
                .collect()
        })
        .collect();
    out.header(0, "Conditions:");
    out.table(1, &headers, &rows);
}

fn containers(level: usize, spec: &Value, status: Option<&Value>, out: &mut Out) {
    for (title, key, statuses) in [
        (
            "Init Containers:",
            "initContainers",
            "initContainerStatuses",
        ),
        ("Containers:", "containers", "containerStatuses"),
        (
            "Ephemeral Containers:",
            "ephemeralContainers",
            "ephemeralContainerStatuses",
        ),
    ] {
        let list = spec.get(key).and_then(Value::as_array);
        let Some(list) = list.filter(|l| !l.is_empty()) else {
            continue;
        };
        out.header(level, title);
        for c in list {
            let name = field_str(c, "name");
            let st = status.and_then(|s| {
                let all = s.get(statuses)?.as_array()?;
                all.iter().find(|x| field_str(x, "name") == name)
            });
            out.header(level + 1, &format!("{name}:"));
            container(level + 2, c, st, out);
        }
    }
}

fn container(level: usize, c: &Value, status: Option<&Value>, out: &mut Out) {
    if let Some(s) = status {
        out.field(level, "Container ID", field_str(s, "containerID"));
    }
    out.field(level, "Image", field_str(c, "image"));
    if let Some(s) = status {
        out.field(level, "Image ID", field_str(s, "imageID"));
    }
    ports(level, c, out);
    for (key, title) in [("command", "Command:"), ("args", "Args:")] {
        let words = arr_at(c, &format!("/{key}"));
        if !words.is_empty() {
            out.header(level, title);
            for w in words {
                out.header(level + 1, &scalar(w));
            }
        }
    }
    if let Some(s) = status {
        state(level, "State", s.get("state"), out);
        let last = s.get("lastState");
        if last
            .and_then(Value::as_object)
            .is_some_and(|l| !l.is_empty())
        {
            state(level, "Last State", last, out);
        }
        out.field(level, "Ready", yes_no(bool_at(s, "/ready")));
        out.field(level, "Restart Count", or(s, "/restartCount", "0"));
    }
    for (key, title) in [("limits", "Limits:"), ("requests", "Requests:")] {
        let list = sorted(c.pointer(&format!("/resources/{key}")));
        if !list.is_empty() {
            out.header(level, title);
            for (k, v) in list {
                out.field(level + 1, k, scalar(v));
            }
        }
    }
    for (key, title) in [
        ("livenessProbe", "Liveness"),
        ("readinessProbe", "Readiness"),
        ("startupProbe", "Startup"),
    ] {
        if let Some(p) = c.get(key) {
            out.field(level, title, probe(p));
        }
    }
    environment(level, c, out);
    mounts(level, c, out);
}

fn ports(level: usize, c: &Value, out: &mut Out) {
    let ports = arr_at(c, "/ports");
    if ports.is_empty() {
        out.field(level, "Port", NONE);
        out.field(level, "Host Port", NONE);
        return;
    }
    let list = |field: &str| {
        let each: Vec<String> = ports
            .iter()
            .map(|p| {
                let port = i64_at(p, field);
                let proto = or(p, "/protocol", "TCP");
                let name = field_str(p, "name");
                if name.is_empty() || field == "/hostPort" {
                    format!("{port}/{proto}")
                } else {
                    format!("{port}/{proto} ({name})")
                }
            })
            .collect();
        each.join(", ")
    };
    let title = |t: &str| {
        if ports.len() > 1 {
            format!("{t}s")
        } else {
            t.to_owned()
        }
    };
    out.field(level, &title("Port"), list("/containerPort"));
    out.field(level, &title("Host Port"), list("/hostPort"));
}

fn state(level: usize, title: &str, state: Option<&Value>, out: &mut Out) {
    let of = |k: &str| state.and_then(|s| s.get(k));
    if let Some(r) = of("running") {
        out.field(level, title, "Running");
        out.field(level + 1, "Started", time_at(r, "/startedAt"));
    } else if let Some(t) = of("terminated") {
        out.field(level, title, "Terminated");
        out.opt(level + 1, "Reason", str_at(t, "/reason"));
        out.opt(level + 1, "Message", str_at(t, "/message"));
        out.field(level + 1, "Exit Code", or(t, "/exitCode", "0"));
        if let Some(signal) = at(t, "/signal") {
            out.field(level + 1, "Signal", signal);
        }
        out.field(level + 1, "Started", time_at(t, "/startedAt"));
        out.field(level + 1, "Finished", time_at(t, "/finishedAt"));
    } else {
        out.field(level, title, "Waiting");
        if let Some(w) = of("waiting") {
            out.opt(level + 1, "Reason", str_at(w, "/reason"));
            out.opt(level + 1, "Message", str_at(w, "/message"));
        }
    }
}

/// `http-get http://:80/ delay=0s timeout=1s period=10s #success=1 #failure=3`.
fn probe(p: &Value) -> String {
    let action = if let Some(h) = p.get("httpGet") {
        format!(
            "http-get {}://{}:{}{}",
            or(h, "/scheme", "http").to_lowercase(),
            str_at(h, "/host"),
            or(h, "/port", ""),
            str_at(h, "/path"),
        )
    } else if let Some(t) = p.get("tcpSocket") {
        format!("tcp-socket {}:{}", str_at(t, "/host"), or(t, "/port", ""))
    } else if let Some(g) = p.get("grpc") {
        format!(
            "grpc <pod>:{} {}",
            or(g, "/port", ""),
            str_at(g, "/service")
        )
    } else if p.get("exec").is_some() {
        format!("exec [{}]", joined(p, "/exec/command", " "))
    } else {
        "unknown".to_owned()
    };
    format!(
        "{action} delay={}s timeout={}s period={}s #success={} #failure={}",
        or(p, "/initialDelaySeconds", "0"),
        or(p, "/timeoutSeconds", "1"),
        or(p, "/periodSeconds", "10"),
        or(p, "/successThreshold", "1"),
        or(p, "/failureThreshold", "3"),
    )
}

/// Variables as in the pod spec. References are named, never resolved.
fn environment(level: usize, c: &Value, out: &mut Out) {
    let from = arr_at(c, "/envFrom");
    if !from.is_empty() {
        out.header(level, "Environment Variables from:");
        for f in from {
            let (kind, source) = match f.get("secretRef") {
                Some(s) => ("Secret", Some(s)),
                None => ("ConfigMap", f.get("configMapRef")),
            };
            let Some(source) = source else { continue };
            let prefix = str_at(f, "/prefix");
            let prefix = if prefix.is_empty() {
                String::new()
            } else {
                format!(" with prefix '{prefix}'")
            };
            out.push_pair(
                level + 1,
                field_str(source, "name"),
                &format!("{kind}{prefix}  Optional: {}", bool_at(source, "/optional")),
            );
        }
    }
    let env = arr_at(c, "/env");
    if env.is_empty() {
        out.field(level, "Environment", NONE);
        return;
    }
    out.header(level, "Environment:");
    for e in env {
        out.field(level + 1, field_str(e, "name"), env_value(e));
    }
}

fn env_value(e: &Value) -> String {
    let Some(from) = e.get("valueFrom") else {
        return str_at(e, "/value").to_owned();
    };
    let keyed = |r: &Value, what: &str| {
        format!(
            "<set to the key '{}' {what} '{}'>  Optional: {}",
            field_str(r, "key"),
            field_str(r, "name"),
            bool_at(r, "/optional")
        )
    };
    if let Some(r) = from.get("secretKeyRef") {
        keyed(r, "in secret")
    } else if let Some(r) = from.get("configMapKeyRef") {
        keyed(r, "of config map")
    } else if let Some(r) = from.get("fieldRef") {
        format!(
            " ({}:{})",
            or(r, "/apiVersion", "v1"),
            field_str(r, "fieldPath")
        )
    } else if let Some(r) = from.get("resourceFieldRef") {
        format!("{} (resource field)", field_str(r, "resource"))
    } else {
        "<set from another source>".to_owned()
    }
}

fn mounts(level: usize, c: &Value, out: &mut Out) {
    let mounts = arr_at(c, "/volumeMounts");
    if mounts.is_empty() {
        out.field(level, "Mounts", NONE);
        return;
    }
    out.header(level, "Mounts:");
    for m in mounts {
        let mode = if bool_at(m, "/readOnly") { "ro" } else { "rw" };
        let sub = str_at(m, "/subPath");
        let sub = if sub.is_empty() {
            String::new()
        } else {
            format!(",path=\"{sub}\"")
        };
        out.header(
            level + 1,
            &format!(
                "{} from {} ({mode}{sub})",
                field_str(m, "mountPath"),
                field_str(m, "name")
            ),
        );
    }
}

fn volumes(level: usize, spec: &Value, out: &mut Out) {
    let volumes = arr_at(spec, "/volumes");
    if volumes.is_empty() {
        out.field(level, "Volumes", NONE);
        return;
    }
    out.header(level, "Volumes:");
    for v in volumes {
        out.header(level + 1, &format!("{}:", field_str(v, "name")));
        let source = v
            .as_object()
            .and_then(|o| o.iter().find(|(k, _)| *k != "name"));
        if let Some((key, fields)) = source {
            volume_source(level + 2, key, fields, out);
        }
    }
}

/// `Type:` and the fields of a volume source (also used by persistent volumes).
pub(super) fn volume_source(level: usize, key: &str, fields: &Value, out: &mut Out) {
    let kind = match key {
        "configMap" => "ConfigMap (a volume populated by a ConfigMap)".to_owned(),
        "secret" => "Secret (a volume populated by a Secret)".to_owned(),
        "emptyDir" => "EmptyDir (a temporary directory that shares a pod's lifetime)".to_owned(),
        "hostPath" => "HostPath (bare host directory volume)".to_owned(),
        "projected" => {
            "Projected (a volume that contains injected data from multiple sources)".to_owned()
        }
        "persistentVolumeClaim" => "PersistentVolumeClaim (a reference to a \
                                    PersistentVolumeClaim in the same namespace)"
            .to_owned(),
        "downwardAPI" => "DownwardAPI (a volume populated by information about the pod)".to_owned(),
        "csi" => "CSI (a Container Storage Interface volume)".to_owned(),
        "nfs" => "NFS (an NFS mount that lasts the lifetime of a pod)".to_owned(),
        other => super::writer::label(other),
    };
    out.field(level, "Type", kind);
    for (k, v) in sorted(Some(fields)) {
        // Lists of items and projections are summarised by their names.
        let value = match v {
            Value::Array(items) => items
                .iter()
                // `{key, path}` items by key, projected sources by their kind.
                .map(|i| {
                    i.get("key").map(scalar).unwrap_or_else(|| {
                        i.as_object()
                            .and_then(|o| o.keys().next().cloned())
                            .unwrap_or_else(|| scalar(i))
                    })
                })
                .collect::<Vec<_>>()
                .join(", "),
            other => scalar(other),
        };
        out.field(level, &label(k), value);
    }
}

fn tolerations(level: usize, spec: &Value, out: &mut Out) {
    let items: Vec<String> = arr_at(spec, "/tolerations")
        .iter()
        .map(|t| {
            let mut s = field_str(t, "key").to_owned();
            if !str_at(t, "/value").is_empty() {
                s.push('=');
                s.push_str(str_at(t, "/value"));
            }
            if !str_at(t, "/effect").is_empty() {
                s.push(':');
                s.push_str(str_at(t, "/effect"));
            }
            if str_at(t, "/operator") == "Exists" {
                s.push_str(if s.is_empty() {
                    "op=Exists"
                } else {
                    " op=Exists"
                });
            }
            if let Some(secs) = at(t, "/tolerationSeconds") {
                s.push_str(&format!(" for {secs}s"));
            }
            s
        })
        .collect();
    out.list(level, "Tolerations", &items);
}
