//! Deterministic generators: pod status defaults, synthetic pods, metrics.

use serde_json::{Value, json};

/// FNV-1a hash, used to derive stable fake IPs and metrics from names.
pub fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Give a pod without `status` a plausible one. `running` seeds fully-started pods;
/// otherwise the pod starts `Pending` (and the server promotes it shortly after).
pub fn default_pod(pod: &mut Value, running: bool) {
    if pod.get("status").is_some_and(Value::is_object)
        && !pod["status"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
    {
        return;
    }
    if running {
        pod["status"] = running_status(pod);
    } else {
        pod["status"] = json!({"phase": "Pending"});
    }
}

/// A fully-started `status` for `pod` (all containers ready).
pub fn running_status(pod: &Value) -> Value {
    let name = pod
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let h = hash(name);
    let started = pod
        .pointer("/metadata/creationTimestamp")
        .and_then(Value::as_str)
        .unwrap_or("2026-01-01T00:00:00Z");
    let statuses: Vec<Value> = pod
        .pointer("/spec/containers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| {
            json!({
                "name": c["name"], "image": c["image"], "imageID": "", "ready": true,
                "restartCount": 0, "started": true,
                "containerID": format!("containerd://{:016x}", hash(&format!("{name}/{}", c["name"]))),
                "state": {"running": {"startedAt": started}},
            })
        })
        .collect();
    json!({
        "phase": "Running",
        "hostIP": format!("192.168.49.{}", 2 + h % 3),
        "podIP": format!("10.244.{}.{}", (h >> 8) % 250, 2 + (h >> 16) % 250),
        "startTime": started,
        "qosClass": "BestEffort",
        "conditions": [
            {"type": "Initialized", "status": "True"},
            {"type": "Ready", "status": "True"},
            {"type": "ContainersReady", "status": "True"},
            {"type": "PodScheduled", "status": "True"},
        ],
        "containerStatuses": statuses,
    })
}

/// The namespace of synthetic pod `i`.
pub fn synthetic_namespace(i: usize) -> String {
    format!("load-{}", i % 10)
}

/// The name of synthetic pod `i`.
pub fn synthetic_name(i: usize) -> String {
    format!("synthetic-{i:05}")
}

/// A synthetic pod number `i` for scale tests, spread over namespaces `load-0..load-9`.
pub fn synthetic_pod(i: usize, nodes: &[String]) -> Value {
    let ns = synthetic_namespace(i);
    let name = synthetic_name(i);
    let node = nodes
        .get(i % nodes.len().max(1))
        .cloned()
        .unwrap_or_default();
    let mut pod = json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": ns, "labels": {"app": format!("synthetic-{}", i % 50), "tier": "load"}, "creationTimestamp": format!("-{}m", 1 + i % 600)},
        "spec": {"nodeName": node, "containers": [{"name": "app", "image": "registry.k8s.io/pause:3.10"}]},
    });
    pod["status"] = match i % 50 {
        7 => {
            json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable"}]})
        }
        13 => json!({
            "phase": "Running", "podIP": "10.244.9.9",
            "containerStatuses": [{"name": "app", "image": "x", "imageID": "", "ready": false, "restartCount": 12,
                "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 5m0s restarting failed container"}}}],
        }),
        _ => running_status(&pod),
    };
    pod
}

/// `base` with a slow wave on top (±30 %, one period a minute, phase from the
/// name), so usage charts move.
fn wobble(base: u64, h: u64) -> u64 {
    let now = jiff::Timestamp::now().as_millisecond();
    #[expect(
        clippy::cast_precision_loss,
        reason = "at most 60 000 ms and a hash below 100 are exact in f64"
    )]
    let t = (now.rem_euclid(60_000) as f64 / 60_000.0 + (h % 100) as f64 / 100.0)
        * std::f64::consts::TAU;
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a made-up usage figure: the wave stays within 70 % to 130 % of `base`"
    )]
    let v = (base as f64 * (1.0 + 0.3 * t.sin())).round() as u64;
    v.max(1)
}

/// `PodMetrics` for `pod`, derived from its name and the time.
pub fn pod_metrics(pod: &Value) -> Option<Value> {
    if pod.pointer("/status/phase").and_then(Value::as_str) != Some("Running") {
        return None;
    }
    let meta = &pod["metadata"];
    let name = meta["name"].as_str()?;
    let containers: Vec<Value> = pod
        .pointer("/spec/containers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| {
            let h = hash(&format!("{name}/{}", c["name"]));
            json!({"name": c["name"], "usage": {
                "cpu": format!("{}m", wobble(1 + h % 250, h)),
                "memory": format!("{}Mi", wobble(4 + (h >> 8) % 400, h)),
            }})
        })
        .collect();
    Some(json!({
        "apiVersion": "metrics.k8s.io/v1beta1", "kind": "PodMetrics",
        "metadata": {"name": name, "namespace": meta["namespace"], "creationTimestamp": crate::store::now_rfc3339(), "labels": meta["labels"]},
        "timestamp": crate::store::now_rfc3339(), "window": "30s", "containers": containers,
    }))
}

/// `NodeMetrics` for `node`.
pub fn node_metrics(node: &Value) -> Option<Value> {
    let name = node.pointer("/metadata/name")?.as_str()?;
    let h = hash(name);
    Some(json!({
        "apiVersion": "metrics.k8s.io/v1beta1", "kind": "NodeMetrics",
        "metadata": {"name": name, "creationTimestamp": crate::store::now_rfc3339()},
        "timestamp": crate::store::now_rfc3339(), "window": "30s",
        "usage": {"cpu": format!("{}m", wobble(150 + h % 900, h)), "memory": format!("{}Mi", wobble(1200 + (h >> 8) % 2500, h))},
    }))
}
