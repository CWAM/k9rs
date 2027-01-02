//! Pods and containers.
//!
//! Ported to Rust, with changes, from k9s (<https://github.com/derailed/k9s>, commit
//! 8aff312), `internal/render/pod.go`, `container.go`, `internal/dao/pod.go`.
//! Copyright Authors of K9s, Apache-2.0. See `NOTICE` in this crate.

use k9rs_core::{CellValue, Health, Quantity, Timestamp};
use serde_json::{Value, json};

use super::util::{
    NONE, arr_at, bool_at, field_str, i64_at, is_deleting, na, port_label, qty_at, str_at, text,
};
use super::{CellFn, Ctx, HealthFn, HealthReport, ts};

const NODE_LOST: &str = "NodeLost";

/// Is the init container spec `c` a sidecar (`restartPolicy: Always`)?
pub(crate) fn is_sidecar(c: &Value) -> bool {
    field_str(c, "restartPolicy") == "Always"
}

// ---------------------------------------------------------------- statuses

/// Ready / restart tallies over the regular container statuses.
struct ContainerStats {
    ready: usize,
    restarts: i64,
    last_restart: Option<Timestamp>,
}

fn container_stats(statuses: &[Value]) -> ContainerStats {
    let mut s = ContainerStats {
        ready: 0,
        restarts: 0,
        last_restart: None,
    };
    for cs in statuses {
        if bool_at(cs, "/ready") {
            s.ready += 1;
        }
        s.restarts += i64_at(cs, "/restartCount");
        if let Some(t) = ts(cs.pointer("/lastState/terminated/finishedAt")) {
            s.last_restart = Some(s.last_restart.map_or(t, |l| l.max(t)));
        }
    }
    s
}

/// `(ready, total, restarts)` over restartable (sidecar) init containers only.
fn sidecar_stats(pod: &Value) -> (usize, usize, i64) {
    let inits = arr_at(pod, "/spec/initContainers");
    let (mut ready, mut total, mut restarts) = (0, 0, 0);
    for cs in arr_at(pod, "/status/initContainerStatuses") {
        let name = field_str(cs, "name");
        if !inits
            .iter()
            .any(|c| field_str(c, "name") == name && is_sidecar(c))
        {
            continue;
        }
        total += 1;
        if bool_at(cs, "/ready") {
            ready += 1;
        }
        restarts += i64_at(cs, "/restartCount");
    }
    (ready, total, restarts)
}

fn readiness_gates(pod: &Value) -> (usize, usize) {
    let gates = arr_at(pod, "/spec/readinessGates");
    let conds = arr_at(pod, "/status/conditions");
    let ready = gates
        .iter()
        .filter(|g| {
            conds.iter().any(|c| {
                field_str(c, "type") == field_str(g, "conditionType")
                    && field_str(c, "status") == "True"
            })
        })
        .count();
    (ready, gates.len())
}

fn pod_ready_condition(pod: &Value) -> bool {
    arr_at(pod, "/status/conditions")
        .iter()
        .any(|c| field_str(c, "type") == "Ready" && field_str(c, "status") == "True")
}

fn check_init_container(cs: &Value, idx: usize, count: usize, restartable: bool) -> Option<String> {
    if let Some(t) = cs.pointer("/state/terminated").filter(|t| !t.is_null()) {
        if i64_at(t, "/exitCode") == 0 || restartable {
            return None;
        }
        let reason = field_str(t, "reason");
        if !reason.is_empty() {
            return Some(format!("Init:{reason}"));
        }
        let sig = i64_at(t, "/signal");
        if sig != 0 {
            return Some(format!("Init:Signal:{sig}"));
        }
        return Some(format!("Init:ExitCode:{}", i64_at(t, "/exitCode")));
    }
    if restartable && bool_at(cs, "/started") {
        return None;
    }
    let waiting = str_at(cs, "/state/waiting/reason");
    if !waiting.is_empty() && waiting != "PodInitializing" {
        return Some(format!("Init:{waiting}"));
    }
    Some(format!("Init:{idx}/{count}"))
}

/// The k9s pod `STATUS` string (`Pod.Phase`): phase/reason, init progress,
/// container waiting/terminated reasons, `Terminating`.
pub(crate) fn pod_phase(pod: &Value) -> String {
    let deleting = is_deleting(pod);
    let mut status = str_at(pod, "/status/phase").to_owned();
    let reason = str_at(pod, "/status/reason");
    if !reason.is_empty() {
        if deleting && reason == NODE_LOST {
            return "Unknown".to_owned();
        }
        status = reason.to_owned();
    }
    if arr_at(pod, "/status/conditions").iter().any(|c| {
        field_str(c, "type") == "PodScheduled" && field_str(c, "reason") == "SchedulingGated"
    }) {
        status = "SchedulingGated".to_owned();
    }

    let inits = arr_at(pod, "/spec/initContainers");
    for (i, cs) in arr_at(pod, "/status/initContainerStatuses")
        .iter()
        .enumerate()
    {
        let name = field_str(cs, "name");
        let restartable = inits
            .iter()
            .any(|c| field_str(c, "name") == name && is_sidecar(c));
        if let Some(s) = check_init_container(cs, i, inits.len(), restartable) {
            return s;
        }
    }

    let mut running = false;
    for cs in arr_at(pod, "/status/containerStatuses").iter().rev() {
        let waiting = str_at(cs, "/state/waiting/reason");
        let term = cs.pointer("/state/terminated").filter(|t| !t.is_null());
        if !waiting.is_empty() {
            status = waiting.to_owned();
        } else if let Some(t) = term {
            let r = field_str(t, "reason");
            status = if !r.is_empty() {
                r.to_owned()
            } else if i64_at(t, "/signal") != 0 {
                format!("Signal:{}", i64_at(t, "/signal"))
            } else {
                format!("ExitCode:{}", i64_at(t, "/exitCode"))
            };
        } else if bool_at(cs, "/ready")
            && cs.pointer("/state/running").is_some_and(|r| !r.is_null())
        {
            running = true;
        }
    }
    if running && status == "Completed" {
        status = "Running".to_owned();
    }
    if deleting {
        "Terminating".to_owned()
    } else {
        status
    }
}

/// The `STATUS` values of the pods k9s' *sanitize* deletes (`toastPhases` in
/// `dao/pod.go`).
const PURGED: &[&str] = &[
    "Completed",
    "Pending",
    "CrashLoopBackOff",
    "Error",
    "ImagePullBackOff",
    "ContainerStatusUnknown",
    "Evicted",
    "OOMKilled",
];

/// The pod's `STATUS`, if it is one that a purge (`:sanitize` in k9s) deletes.
#[must_use]
pub fn purgeable_status(pod: &Value) -> Option<String> {
    Some(pod_phase(pod)).filter(|s| PURGED.contains(&s.as_str()))
}

/// Node a pod is bound to, or pinned to by a `metadata.name` node affinity.
fn pod_node_name(pod: &Value) -> String {
    let n = str_at(pod, "/spec/nodeName");
    if !n.is_empty() {
        return n.to_owned();
    }
    let terms = arr_at(
        pod,
        "/spec/affinity/nodeAffinity/requiredDuringSchedulingIgnoredDuringExecution/nodeSelectorTerms",
    );
    let mut node: Option<&str> = None;
    for t in terms {
        let name = arr_at(t, "/matchFields")
            .iter()
            .find(|f| field_str(f, "key") == "metadata.name" && field_str(f, "operator") == "In")
            .and_then(|f| f.pointer("/values/0"))
            .and_then(Value::as_str);
        match (name, node) {
            (None, _) => return String::new(),
            (Some(n), None) => node = Some(n),
            (Some(n), Some(prev)) if n != prev => return String::new(),
            _ => {}
        }
    }
    node.unwrap_or_default().to_owned()
}

// ------------------------------------------------------------ cell functions

/// `(ready, total)` of the `READY` column: containers and sidecars.
pub(crate) fn ready_counts(pod: &Value) -> (usize, usize) {
    let s = container_stats(arr_at(pod, "/status/containerStatuses"));
    let (ir, it, _) = sidecar_stats(pod);
    (s.ready + ir, arr_at(pod, "/spec/containers").len() + it)
}

fn pod_ready(c: &Ctx<'_>) -> CellValue {
    let (ready, total) = ready_counts(c.obj);
    text(format!("{ready}/{total}"))
}

fn pod_status(c: &Ctx<'_>) -> CellValue {
    text(pod_phase(c.obj))
}

fn pod_restarts(c: &Ctx<'_>) -> CellValue {
    let s = container_stats(arr_at(c.obj, "/status/containerStatuses"));
    CellValue::Int(s.restarts + sidecar_stats(c.obj).2)
}

fn pod_last_restart(c: &Ctx<'_>) -> CellValue {
    container_stats(arr_at(c.obj, "/status/containerStatuses"))
        .last_restart
        .map_or(CellValue::Missing, CellValue::Timestamp)
}

fn pod_ip(c: &Ctx<'_>) -> CellValue {
    text(na(str_at(c.obj, "/status/podIP")))
}

fn pod_node(c: &Ctx<'_>) -> CellValue {
    text(na(&pod_node_name(c.obj)))
}

fn pod_service_account(c: &Ctx<'_>) -> CellValue {
    text(na(str_at(c.obj, "/spec/serviceAccountName")))
}

fn pod_nominated(c: &Ctx<'_>) -> CellValue {
    text(na(str_at(c.obj, "/status/nominatedNodeName")))
}

fn pod_readiness_gates(c: &Ctx<'_>) -> CellValue {
    let (r, t) = readiness_gates(c.obj);
    text(if t == 0 {
        NONE.to_owned()
    } else {
        format!("{r}/{t}")
    })
}

fn pod_qos(c: &Ctx<'_>) -> CellValue {
    text(match str_at(c.obj, "/status/qosClass") {
        "Guaranteed" => "GA",
        "Burstable" => "BU",
        _ => "BE",
    })
}

// --------------------------------------------------------------- resources

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Res {
    req_cpu: Quantity,
    req_mem: Quantity,
    req_gpu: Quantity,
    req_eph: Quantity,
    lim_cpu: Quantity,
    lim_mem: Quantity,
    lim_gpu: Quantity,
    lim_eph: Quantity,
}

fn gpu_of(list: &Value) -> Quantity {
    super::gpu_value(list, |_| true)
        .and_then(Value::as_str)
        .and_then(|s| Quantity::parse(s).ok())
        .unwrap_or_default()
}

fn add_container(r: &mut Res, c: &Value) {
    let lim = c
        .pointer("/resources/limits")
        .filter(|l| l.as_object().is_some_and(|o| !o.is_empty()));
    let req = c
        .pointer("/resources/requests")
        .filter(|l| l.as_object().is_some_and(|o| !o.is_empty()))
        .or(lim);
    if let Some(req) = req {
        r.req_cpu = r.req_cpu.saturating_add(qty_at(req, "/cpu"));
        r.req_mem = r.req_mem.saturating_add(qty_at(req, "/memory"));
        r.req_gpu = r.req_gpu.saturating_add(gpu_of(req));
        r.req_eph = r.req_eph.saturating_add(qty_at(req, "/ephemeral-storage"));
    }
    if let Some(lim) = lim {
        r.lim_cpu = r.lim_cpu.saturating_add(qty_at(lim, "/cpu"));
        r.lim_mem = r.lim_mem.saturating_add(qty_at(lim, "/memory"));
        r.lim_gpu = r.lim_gpu.saturating_add(gpu_of(lim));
        r.lim_eph = r.lim_eph.saturating_add(qty_at(lim, "/ephemeral-storage"));
    }
}

/// Requests/limits for the row's object: one container, or a pod
/// (sidecar init containers + containers, as k9s `gatherPodMX`).
fn resources_of(c: &Ctx<'_>) -> Res {
    c.resources.unwrap_or_else(|| pod_resources(c.obj))
}

/// [`resources_of`] read from the object itself.
pub(crate) fn pod_resources(obj: &Value) -> Res {
    let mut r = Res::default();
    if let Some(c) = obj.get("container") {
        add_container(&mut r, c);
        return r;
    }
    for c in arr_at(obj, "/spec/initContainers")
        .iter()
        .filter(|c| is_sidecar(c))
    {
        add_container(&mut r, c);
    }
    for c in arr_at(obj, "/spec/containers") {
        add_container(&mut r, c);
    }
    r
}

fn cpu_usage(c: &Ctx<'_>) -> CellValue {
    c.metrics
        .map_or(CellValue::Missing, |m| CellValue::Quantity(m.cpu))
}

fn mem_usage(c: &Ctx<'_>) -> CellValue {
    c.metrics
        .map_or(CellValue::Missing, |m| CellValue::Quantity(m.memory))
}

fn cpu_req_lim(c: &Ctx<'_>) -> CellValue {
    let r = resources_of(c);
    text(format!(
        "{}:{}",
        r.req_cpu.format_cpu_k9s(),
        r.lim_cpu.format_cpu_k9s()
    ))
}

fn mem_req_lim(c: &Ctx<'_>) -> CellValue {
    let r = resources_of(c);
    text(format!(
        "{}:{}",
        r.req_mem.format_mem_k9s(),
        r.lim_mem.format_mem_k9s()
    ))
}

fn gpu_req_lim(c: &Ctx<'_>) -> CellValue {
    let r = resources_of(c);
    text(format!("{}:{}", r.req_gpu.as_bytes(), r.lim_gpu.as_bytes()))
}

fn eph_req_lim(c: &Ctx<'_>) -> CellValue {
    let r = resources_of(c);
    text(format!(
        "{}:{}",
        r.req_eph.format_mem_k9s(),
        r.lim_eph.format_mem_k9s()
    ))
}

fn pct(used: Option<Quantity>, denom: Quantity) -> CellValue {
    used.and_then(|u| u.percent_of(denom))
        .map_or(CellValue::Missing, |p| CellValue::Percent(p.floor()))
}

fn cpu_pct_req(c: &Ctx<'_>) -> CellValue {
    pct(c.metrics.map(|m| m.cpu), resources_of(c).req_cpu)
}

fn cpu_pct_lim(c: &Ctx<'_>) -> CellValue {
    pct(c.metrics.map(|m| m.cpu), resources_of(c).lim_cpu)
}

fn mem_pct_req(c: &Ctx<'_>) -> CellValue {
    pct(c.metrics.map(|m| m.memory), resources_of(c).req_mem)
}

fn mem_pct_lim(c: &Ctx<'_>) -> CellValue {
    pct(c.metrics.map(|m| m.memory), resources_of(c).lim_mem)
}

// ------------------------------------------------------------------ health

fn pod_health(c: &Ctx<'_>) -> HealthReport {
    let pod = c.obj;
    let phase = pod_phase(pod);
    let s = container_stats(arr_at(pod, "/status/containerStatuses"));
    let (ir, it, _) = sidecar_stats(pod);
    let (cr, ct) = (
        s.ready + ir,
        arr_at(pod, "/status/containerStatuses").len() + it,
    );
    let (rgr, rgt) = readiness_gates(pod);

    let msg = if phase == "Completed" {
        String::new()
    } else if cr != ct || ct == 0 {
        format!("container ready check failed: {cr} of {ct}")
    } else if rgt > 0 && rgr != rgt {
        format!("readiness gate check failed: {rgr} of {rgt}")
    } else if !pod_ready_condition(pod) {
        "pod condition ready is false".to_owned()
    } else if phase == "Terminating" {
        "pod is terminating".to_owned()
    } else {
        String::new()
    };
    let health = match phase.as_str() {
        "Pending" | "ContainerCreating" | "SchedulingGated" | "PodInitializing" | "Terminating" => {
            Health::Warn
        }
        "Initialized" => Health::Ok,
        "Completed" => Health::Completed,
        _ if msg.is_empty() => Health::Ok,
        _ => Health::Error,
    };
    HealthReport::new(health, msg)
}

// -------------------------------------------------------------- containers

/// Synthesise one object per container of `pod` (init containers first) so the
/// `v1/containers` descriptor renders them like any other kind.
pub(crate) fn container_objects(pod: &Value) -> Vec<Value> {
    let ns = str_at(pod, "/metadata/namespace");
    let pname = str_at(pod, "/metadata/name");
    let created = pod
        .pointer("/metadata/creationTimestamp")
        .cloned()
        .unwrap_or(Value::Null);
    let mut out = Vec::new();
    for (kind, spec_key, status_key) in [
        ("I", "initContainers", "initContainerStatuses"),
        ("", "containers", "containerStatuses"),
    ] {
        let statuses = arr_at(pod, &format!("/status/{status_key}"));
        for (i, c) in arr_at(pod, &format!("/spec/{spec_key}")).iter().enumerate() {
            let name = field_str(c, "name");
            let st = statuses.iter().find(|s| field_str(s, "name") == name);
            out.push(json!({
                "metadata": {"name": name, "namespace": ns, "creationTimestamp": created},
                "idx": format!("{kind}{}", i + 1),
                "container": c,
                "status": st.cloned().unwrap_or(Value::Null),
                "pod": {"name": pname, "namespace": ns},
            }));
        }
    }
    out
}

fn container_idx(c: &Ctx<'_>) -> CellValue {
    text(field_str(c.obj, "idx"))
}

fn container_state(c: &Ctx<'_>) -> CellValue {
    let Some(st) = c.obj.pointer("/status/state").filter(|s| s.is_object()) else {
        return text(NONE);
    };
    let reason = |k: &str, dflt: &str| {
        let r = str_at(st, &format!("/{k}/reason"));
        if r.is_empty() {
            dflt.to_owned()
        } else {
            r.to_owned()
        }
    };
    text(if st.get("waiting").is_some_and(|v| !v.is_null()) {
        reason("waiting", "Waiting")
    } else if st.get("terminated").is_some_and(|v| !v.is_null()) {
        reason("terminated", "Terminating")
    } else if st.get("running").is_some_and(|v| !v.is_null()) {
        "Running".to_owned()
    } else {
        NONE.to_owned()
    })
}

fn container_ready(c: &Ctx<'_>) -> CellValue {
    CellValue::Bool(bool_at(c.obj, "/status/ready"))
}

fn container_restarts(c: &Ctx<'_>) -> CellValue {
    CellValue::Int(i64_at(c.obj, "/status/restartCount"))
}

fn container_probes(c: &Ctx<'_>) -> CellValue {
    let on = |k: &str| {
        if c.obj
            .pointer(&format!("/container/{k}"))
            .is_some_and(|v| !v.is_null())
        {
            "on"
        } else {
            "off"
        }
    };
    text(format!(
        "{}:{}:{}",
        on("livenessProbe"),
        on("readinessProbe"),
        on("startupProbe")
    ))
}

fn container_ports(c: &Ctx<'_>) -> CellValue {
    let ports: Vec<String> = arr_at(c.obj, "/container/ports")
        .iter()
        .map(|p| port_label(p, &i64_at(p, "/containerPort").to_string()))
        .collect();
    text(ports.join(","))
}

fn container_health(c: &Ctx<'_>) -> HealthReport {
    let state = match container_state(c) {
        CellValue::Text(s) => s,
        _ => String::new(),
    };
    if state == "Completed" {
        return HealthReport::new(Health::Completed, "");
    }
    if !bool_at(c.obj, "/status/ready") {
        return HealthReport::new(Health::Error, "container is not ready");
    }
    HealthReport::ok()
}

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("pod_ready", pod_ready),
    ("pod_status", pod_status),
    ("pod_restarts", pod_restarts),
    ("pod_last_restart", pod_last_restart),
    ("pod_ip", pod_ip),
    ("pod_node", pod_node),
    ("pod_service_account", pod_service_account),
    ("pod_nominated_node", pod_nominated),
    ("pod_readiness_gates", pod_readiness_gates),
    ("pod_qos", pod_qos),
    ("cpu_usage", cpu_usage),
    ("mem_usage", mem_usage),
    ("cpu_req_lim", cpu_req_lim),
    ("mem_req_lim", mem_req_lim),
    ("gpu_req_lim", gpu_req_lim),
    ("eph_req_lim", eph_req_lim),
    ("cpu_pct_of_request", cpu_pct_req),
    ("cpu_pct_of_limit", cpu_pct_lim),
    ("mem_pct_of_request", mem_pct_req),
    ("mem_pct_of_limit", mem_pct_lim),
    ("container_idx", container_idx),
    ("container_state", container_state),
    ("container_ready", container_ready),
    ("container_restarts", container_restarts),
    ("container_probes", container_probes),
    ("container_ports", container_ports),
];

pub(super) const HEALTH_FNS: &[(&str, HealthFn)] = &[
    ("pod_health", pod_health),
    ("container_health", container_health),
];
