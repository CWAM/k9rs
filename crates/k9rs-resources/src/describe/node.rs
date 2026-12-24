//! Nodes: conditions, capacity, the pods on the node and what they reserve.

use k9rs_core::Quantity;
use serde_json::Value;

use super::Cx;
use super::generic::{annotations, labels};
use super::pod::conditions;
use super::writer::*;
use crate::capacity::{Amounts, effective_pod_resources};
use crate::funcs::util::qty_at;

const ROLE_PREFIX: &str = "node-role.kubernetes.io/";

fn resource_list(o: &Value, title: &str, ptr: &str, out: &mut Out) {
    out.header(0, title);
    for (k, v) in sorted(o.pointer(ptr)) {
        out.field(1, k, scalar(v));
    }
}

/// `250m (6%)`: an amount and its share of `whole`.
fn share(amount: Quantity, whole: Quantity, text: fn(Quantity) -> String) -> String {
    let percent = amount.percent_of(whole).unwrap_or(0.0).floor();
    format!("{} ({percent}%)", text(amount))
}

fn columns(requests: Amounts, limits: Amounts, whole: Amounts) -> [String; 4] {
    [
        share(requests.cpu, whole.cpu, Quantity::format_cpu),
        share(limits.cpu, whole.cpu, Quantity::format_cpu),
        share(requests.memory, whole.memory, Quantity::format_mem),
        share(limits.memory, whole.memory, Quantity::format_mem),
    ]
}

fn lease(cx: &Cx<'_>, out: &mut Out) {
    let Some(lease) = &cx.related.lease else {
        return;
    };
    let when = |ptr: &str| {
        let t = time_at(lease, ptr);
        if t.is_empty() {
            "<unset>".to_owned()
        } else {
            t
        }
    };
    out.header(0, "Lease:");
    let holder = or(lease, "/spec/holderIdentity", "<unset>");
    out.field(1, "HolderIdentity", holder);
    out.field(1, "AcquireTime", when("/spec/acquireTime"));
    out.field(1, "RenewTime", when("/spec/renewTime"));
}

fn pods(cx: &Cx<'_>, out: &mut Out) {
    let Some(pods) = &cx.related.pods else { return };
    let allocatable = Amounts {
        cpu: qty_at(cx.obj, "/status/allocatable/cpu"),
        memory: qty_at(cx.obj, "/status/allocatable/memory"),
    };
    let running = pods
        .iter()
        .filter(|p| !matches!(str_at(p, "/status/phase"), "Succeeded" | "Failed"));
    let (mut requests, mut limits) = (Amounts::default(), Amounts::default());
    let mut rows = Vec::new();
    for p in running {
        let req = effective_pod_resources(p, "requests");
        let lim = effective_pod_resources(p, "limits");
        requests = requests.plus(req);
        limits = limits.plus(lim);
        let mut row = vec![
            str_at(p, "/metadata/namespace").to_owned(),
            str_at(p, "/metadata/name").to_owned(),
        ];
        row.extend(columns(req, lim, allocatable));
        let created = str_at(p, "/metadata/creationTimestamp").parse().ok();
        row.push(age(cx.now, created));
        rows.push(row);
    }
    out.field(
        0,
        "Non-terminated Pods",
        format!("({} in total)", rows.len()),
    );
    out.table(
        1,
        &[
            "Namespace",
            "Name",
            "CPU Requests",
            "CPU Limits",
            "Memory Requests",
            "Memory Limits",
            "Age",
        ],
        &rows,
    );
    let [cpu_req, cpu_lim, mem_req, mem_lim] = columns(requests, limits, allocatable);
    out.header(0, "Allocated resources:");
    out.header(
        1,
        "(Total limits may be over 100 percent, i.e., overcommitted.)",
    );
    out.table(
        1,
        &["Resource", "Requests", "Limits"],
        &[
            vec!["cpu".to_owned(), cpu_req, cpu_lim],
            vec!["memory".to_owned(), mem_req, mem_lim],
        ],
    );
}

pub(super) fn node(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    out.field(0, "Name", str_at(o, "/metadata/name"));
    let roles: Vec<String> = sorted(o.pointer("/metadata/labels"))
        .into_iter()
        .filter_map(|(k, _)| k.strip_prefix(ROLE_PREFIX))
        .map(str::to_owned)
        .collect();
    out.list(0, "Roles", &roles);
    labels(cx, out);
    annotations(0, o.get("metadata"), out);
    out.field(
        0,
        "CreationTimestamp",
        time_at(o, "/metadata/creationTimestamp"),
    );
    let taints: Vec<String> = arr_at(o, "/spec/taints")
        .iter()
        .map(|t| {
            let value = str_at(t, "/value");
            let eq = if value.is_empty() { "" } else { "=" };
            format!(
                "{}{eq}{value}:{}",
                field_str(t, "key"),
                field_str(t, "effect")
            )
        })
        .collect();
    out.list(0, "Taints", &taints);
    out.field(
        0,
        "Unschedulable",
        bool_at(o, "/spec/unschedulable").to_string(),
    );
    lease(cx, out);
    conditions(
        o,
        &[
            ("LastHeartbeatTime", "lastHeartbeatTime"),
            ("LastTransitionTime", "lastTransitionTime"),
            ("Reason", "reason"),
            ("Message", "message"),
        ],
        out,
    );
    out.header(0, "Addresses:");
    for a in arr_at(o, "/status/addresses") {
        out.field(1, field_str(a, "type"), field_str(a, "address"));
    }
    resource_list(o, "Capacity:", "/status/capacity", out);
    resource_list(o, "Allocatable:", "/status/allocatable", out);
    out.header(0, "System Info:");
    for (key, field) in [
        ("Machine ID", "machineID"),
        ("System UUID", "systemUUID"),
        ("Boot ID", "bootID"),
        ("Kernel Version", "kernelVersion"),
        ("OS Image", "osImage"),
        ("Operating System", "operatingSystem"),
        ("Architecture", "architecture"),
        ("Container Runtime Version", "containerRuntimeVersion"),
        ("Kubelet Version", "kubeletVersion"),
        ("Kube-Proxy Version", "kubeProxyVersion"),
    ] {
        if let Some(v) = at(o, &format!("/status/nodeInfo/{field}")) {
            out.field(1, key, v);
        }
    }
    out.opt(0, "PodCIDR", str_at(o, "/spec/podCIDR"));
    out.opt(0, "PodCIDRs", &joined(o, "/spec/podCIDRs", ","));
    out.opt(0, "ProviderID", str_at(o, "/spec/providerID"));
    pods(cx, out);
}
