//! What uses a ConfigMap, Secret, ServiceAccount, claim or PriorityClass
//! (k9s' `u`, `dao/*.go` `Scan` and `ScanSA`).
//!
//! As in k9s the answer names workloads: Deployments, DaemonSets,
//! StatefulSets, CronJobs and Jobs, by their pod template. Beyond k9s it also
//! names pods that no controller owns, which would otherwise be missed.

use k9rs_core::Gvr;
use serde_json::Value;

use crate::tree::{claim_template_refs, pod_refs};

/// The kinds (plural) that can be asked about.
pub const USED_BY: &[&str] = &[
    "configmaps",
    "secrets",
    "serviceaccounts",
    "persistentvolumeclaims",
    "priorityclasses",
];

/// The kinds that are searched for users.
#[must_use]
pub fn referrer_kinds() -> [Gvr; 6] {
    [
        Gvr::deployments(),
        Gvr::daemonsets(),
        Gvr::statefulsets(),
        Gvr::cronjobs(),
        Gvr::jobs(),
        Gvr::pods(),
    ]
}

/// Does `obj`, of the plural `kind`, use the object `name` of the plural
/// `target`? Namespaces are the caller's business.
#[must_use]
pub fn uses(kind: &str, obj: &Value, target: &str, name: &str) -> bool {
    let path = match kind {
        // An owned pod is its controller's doing.
        "pods" if obj.pointer("/metadata/ownerReferences/0").is_some() => return false,
        "pods" => "/spec",
        "cronjobs" => "/spec/jobTemplate/spec/template/spec",
        _ => "/spec/template/spec",
    };
    if kind == "statefulsets" && target == "persistentvolumeclaims" {
        let set = obj.pointer("/metadata/name").and_then(Value::as_str);
        let claimed = obj
            .get("spec")
            .map(|s| claim_template_refs(set.unwrap_or_default(), s))
            .unwrap_or_default();
        if claimed.iter().any(|(_, n)| n == name) {
            return true;
        }
    }
    let Some(spec) = obj.pointer(path) else {
        return false;
    };
    if target == "priorityclasses" {
        return spec.get("priorityClassName").and_then(Value::as_str) == Some(name);
    }
    let pod = obj.pointer("/metadata/name").and_then(Value::as_str);
    pod_refs(pod.unwrap_or_default(), spec)
        .iter()
        .any(|(r, n)| *r == target && n == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn templates_volumes_and_environment_count() {
        let spec = json!({
            "serviceAccountName": "bot", "priorityClassName": "high",
            "imagePullSecrets": [{"name": "pull"}],
            "volumes": [{"name": "v", "persistentVolumeClaim": {"claimName": "data"}}],
            "containers": [{"envFrom": [{"configMapRef": {"name": "env"}}],
                "env": [{"valueFrom": {"secretKeyRef": {"name": "key"}}}]}]});
        let dep = json!({"spec": {"template": {"spec": spec}}});
        let cron = json!({"spec": {"jobTemplate": {"spec": {"template": {"spec": spec}}}}});
        for (target, name) in [
            ("configmaps", "env"),
            ("secrets", "key"),
            ("secrets", "pull"),
            ("serviceaccounts", "bot"),
            ("persistentvolumeclaims", "data"),
            ("priorityclasses", "high"),
        ] {
            assert!(uses("deployments", &dep, target, name), "{target} {name}");
            assert!(uses("cronjobs", &cron, target, name), "{target} {name}");
            assert!(!uses("deployments", &dep, target, "other"), "{target}");
        }
    }

    #[test]
    fn only_bare_pods_and_the_default_account() {
        let bare = json!({"metadata": {"name": "p"}, "spec": {}});
        let owned = json!({"metadata": {"ownerReferences": [{}]}, "spec": {}});
        assert!(uses("pods", &bare, "serviceaccounts", "default"));
        assert!(!uses("pods", &owned, "serviceaccounts", "default"));
    }

    #[test]
    fn a_stateful_sets_own_claims_count() {
        let set = json!({"metadata": {"name": "db"}, "spec": {"replicas": 2,
            "volumeClaimTemplates": [{"metadata": {"name": "data"}}]}});
        let claims = "persistentvolumeclaims";
        assert!(uses("statefulsets", &set, claims, "data-db-1"));
        assert!(!uses("statefulsets", &set, claims, "data-db-2"));
    }
}
