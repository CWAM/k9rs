//! Persistent volume claims and persistent volumes.

use serde_json::Value;

use super::Cx;
use super::generic::{annotations, labels, name};
use super::pod::{conditions, volume_source};
use super::writer::*;

fn finalizers(cx: &Cx<'_>, out: &mut Out) {
    let all = joined(cx.obj, "/metadata/finalizers", " ");
    out.field(0, "Finalizers", format!("[{all}]"));
}

fn status(cx: &Cx<'_>, out: &mut Out) {
    if let Some(deleted) = at(cx.obj, "/metadata/deletionTimestamp") {
        let since = age(cx.now, deleted.parse().ok());
        out.field(0, "Status", format!("Terminating (lasts {since})"));
    } else {
        out.field(0, "Status", str_at(cx.obj, "/status/phase"));
    }
}

/// Names of the pods that mount the claim called `claim`.
fn used_by(pods: &[Value], claim: &str) -> Vec<String> {
    pods.iter()
        .filter(|p| {
            arr_at(p, "/spec/volumes")
                .iter()
                .any(|v| str_at(v, "/persistentVolumeClaim/claimName") == claim)
        })
        .map(|p| str_at(p, "/metadata/name").to_owned())
        .collect()
}

pub(super) fn claim(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    name(cx, out);
    out.field(0, "StorageClass", str_at(o, "/spec/storageClassName"));
    status(cx, out);
    out.field(0, "Volume", str_at(o, "/spec/volumeName"));
    labels(cx, out);
    annotations(0, o.get("metadata"), out);
    finalizers(cx, out);
    out.field(0, "Capacity", str_at(o, "/status/capacity/storage"));
    out.field(0, "Access Modes", joined(o, "/status/accessModes", ","));
    out.field(0, "VolumeMode", or(o, "/spec/volumeMode", "Filesystem"));
    if let Some(pods) = &cx.related.pods {
        out.list(0, "Used By", &used_by(pods, str_at(o, "/metadata/name")));
    }
    conditions(
        o,
        &[
            ("LastTransitionTime", "lastTransitionTime"),
            ("Reason", "reason"),
            ("Message", "message"),
        ],
        out,
    );
}

/// Fields of a volume spec that are not its source.
const NOT_SOURCES: [&str; 8] = [
    "accessModes",
    "capacity",
    "claimRef",
    "mountOptions",
    "nodeAffinity",
    "persistentVolumeReclaimPolicy",
    "storageClassName",
    "volumeMode",
];

pub(super) fn volume(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    out.field(0, "Name", str_at(o, "/metadata/name"));
    labels(cx, out);
    annotations(0, o.get("metadata"), out);
    finalizers(cx, out);
    out.field(0, "StorageClass", str_at(o, "/spec/storageClassName"));
    status(cx, out);
    let claim = match str_at(o, "/spec/claimRef/name") {
        "" => String::new(),
        name => format!("{}/{name}", str_at(o, "/spec/claimRef/namespace")),
    };
    out.field(0, "Claim", claim);
    out.field(
        0,
        "Reclaim Policy",
        str_at(o, "/spec/persistentVolumeReclaimPolicy"),
    );
    out.field(0, "Access Modes", joined(o, "/spec/accessModes", ","));
    out.field(0, "VolumeMode", or(o, "/spec/volumeMode", "Filesystem"));
    out.field(0, "Capacity", str_at(o, "/spec/capacity/storage"));
    match o.pointer("/spec/nodeAffinity") {
        Some(affinity) => super::generic::tree(0, "nodeAffinity", affinity, out),
        None => out.field(0, "Node Affinity", NONE),
    }
    out.field(0, "Message", str_at(o, "/status/message"));
    out.header(0, "Source:");
    for (key, fields) in sorted(o.get("spec")) {
        if !NOT_SOURCES.contains(&key.as_str()) {
            volume_source(1, key, fields, out);
        }
    }
}
