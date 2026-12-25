//! Snapshots of `describe` for one object of every describer.

use k9rs_core::{Gvr, Related, Timestamp};
use k9rs_resources::describe::describe;
use serde_json::{Value, json};

const FIXTURES: &str = include_str!("../fixtures/describe.yaml");

fn now() -> Timestamp {
    "2026-01-02T12:00:00Z".parse().expect("timestamp")
}

fn fixtures() -> Vec<(Gvr, Value)> {
    serde_saphyr::from_multiple::<Value>(FIXTURES)
        .expect("fixtures parse")
        .into_iter()
        .map(|mut obj| {
            let gvr = obj
                .as_object_mut()
                .and_then(|o| o.remove("_gvr"))
                .expect("_gvr");
            let (group, resource) = gvr
                .as_str()
                .and_then(|s| s.split_once('/'))
                .expect("group/resource");
            (Gvr::new(group, "v1", resource), obj)
        })
        .collect()
}

fn fixture(resource: &str) -> (Gvr, Value) {
    fixtures()
        .into_iter()
        .find(|(g, _)| g.resource == resource)
        .unwrap_or_else(|| panic!("no fixture for {resource}"))
}

fn event(reason: &str, count: u64) -> Value {
    json!({
        "type": "Warning", "reason": reason, "message": "Back-off restarting\nfailed container",
        "count": count, "firstTimestamp": "2026-01-02T10:00:00Z",
        "lastTimestamp": "2026-01-02T11:57:00Z", "source": {"component": "kubelet"},
    })
}

/// What the cluster would add for the kinds that show other objects.
fn related(resource: &str) -> Related {
    let pod = |name: &str, phase: &str, claim: &str| {
        json!({
            "metadata": {"name": name, "namespace": "shop", "creationTimestamp": "2026-01-01T12:00:00Z"},
            "spec": {
                "containers": [{"name": "c", "resources": {
                    "requests": {"cpu": "500m", "memory": "1Gi"}, "limits": {"cpu": "1"}}}],
                "volumes": [{"name": "v", "persistentVolumeClaim": {"claimName": claim}}],
            },
            "status": {"phase": phase},
        })
    };
    let owned = |name: &str, kind: &str, parent: &str, phase: &str| {
        let mut p = pod(name, phase, "x");
        p["metadata"]["ownerReferences"] =
            json!([{"kind": kind, "name": parent, "controller": true}]);
        p
    };
    let replica_set = |name: &str, image: &str, want: u64, have: u64| {
        json!({
            "metadata": {"name": name, "ownerReferences": [
                {"kind": "Deployment", "name": "web", "controller": true}]},
            "spec": {"replicas": want, "template": {
                "metadata": {"labels": {"app": "web", "pod-template-hash": name}},
                "spec": {"containers": [
                    {"name": "nginx", "image": image, "ports": [{"containerPort": 80}]}]}}},
            "status": {"replicas": have},
        })
    };
    let mut r = Related::default();
    match resource {
        "pods" => r.events = vec![event("BackOff", 12), event("Pulled", 1)],
        "nodes" => {
            r.pods = Some(vec![
                pod("web-1", "Running", "x"),
                pod("done", "Succeeded", "x"),
            ]);
            r.lease = Some(json!({"spec": {"holderIdentity": "worker-1",
                "renewTime": "2026-01-02T11:59:55.000000Z"}}));
        }
        "deployments" => {
            r.replica_sets = Some(vec![
                replica_set("web-old", "nginx:1.26", 1, 1),
                replica_set("web-idle", "nginx:1.25", 0, 0),
                replica_set("web-new", "nginx:1.27", 3, 2),
            ]);
        }
        "replicasets" => {
            r.pods = Some(vec![
                owned("web-1", "ReplicaSet", "web-7d9", "Running"),
                owned("web-2", "ReplicaSet", "web-7d9", "Pending"),
                owned("stray", "ReplicaSet", "other", "Running"),
            ]);
        }
        "statefulsets" => {
            r.pods = Some(vec![owned("db-0", "StatefulSet", "db", "Running")]);
        }
        "daemonsets" => {
            r.pods = Some(vec![
                owned("agent-a", "DaemonSet", "agent", "Running"),
                owned("agent-b", "DaemonSet", "agent", "Failed"),
            ]);
        }
        "ingresses" => {
            // `web` exists; `api` does not.
            r.services = Some(vec![json!({"metadata": {"name": "web"},
                "spec": {"ports": [{"name": "http", "port": 80}]}})]);
            r.endpoint_slices = Some(vec![json!({
                "metadata": {"labels": {"kubernetes.io/service-name": "web"}},
                "ports": [{"name": "http", "port": 8080}],
                "endpoints": [{"addresses": ["10.0.0.7"]}],
            })]);
        }
        "persistentvolumeclaims" => {
            r.pods = Some(vec![
                pod("web-1", "Running", "web-data"),
                pod("other", "Running", "x"),
            ]);
        }
        "services" => {
            r.endpoint_slices = Some(vec![json!({
                "ports": [{"name": "http", "port": 8080}],
                "endpoints": [
                    {"addresses": ["10.0.0.7"], "conditions": {"ready": true}},
                    {"addresses": ["10.0.0.8"], "conditions": {"ready": false}},
                    {"addresses": ["10.0.0.9"]},
                ],
            })]);
        }
        "namespaces" => {
            r.quotas = vec![json!({"metadata": {"name": "q"},
                "status": {"hard": {"pods": "10", "cpu": "4"}, "used": {"pods": "3"}}})];
            r.limit_ranges = vec![json!({"spec": {"limits": [{"type": "Container",
                "default": {"cpu": "500m"}, "defaultRequest": {"cpu": "100m"},
                "max": {"memory": "1Gi"}}]}})];
        }
        _ => {}
    }
    r
}

#[test]
fn every_describer_has_a_snapshot() {
    for (gvr, obj) in fixtures() {
        let text = describe(&gvr, &obj, &related(&gvr.resource), now());
        insta::assert_snapshot!(gvr.resource.clone(), text);
    }
}

#[test]
fn secret_values_never_appear() {
    let (gvr, obj) = fixture("secrets");
    // With and without the fields that name the kind: dispatch is by GVR.
    let mut bare = obj.clone();
    for field in ["kind", "apiVersion"] {
        bare.as_object_mut().expect("object").remove(field);
    }
    for obj in [obj, bare] {
        let text = describe(&gvr, &obj, &Related::default(), now());
        for secret in ["aHVudGVyMg", "hunter2", "YWRtaW4", "admin", "plain-s3cret"] {
            assert!(!text.contains(secret), "{secret} leaked:\n{text}");
        }
        assert!(text.contains("password:  7 bytes"), "{text}");
        assert!(text.contains("user:      5 bytes"), "{text}");
    }
}

#[test]
fn unreadable_related_data_is_said_not_guessed() {
    let (gvr, obj) = fixture("services");
    let related = Related {
        events_error: Some("events is forbidden".into()),
        ..Related::default()
    };
    let text = describe(&gvr, &obj, &related, now());
    assert!(
        text.contains("Endpoints:                <unknown>"),
        "{text}"
    );
    assert!(
        text.ends_with("Events:  <unavailable: events is forbidden>\n"),
        "{text}"
    );
}

#[test]
fn control_characters_cannot_reach_the_terminal() {
    let gvr = Gvr::core("v1", "configmaps");
    let obj = json!({"metadata": {"name": "a\u{1b}[31m\u{1}b", "annotations": {"n": "x\ny"}},
        "data": {"k": "v\u{1b}]0;title\u{7}"}});
    let text = describe(&gvr, &obj, &Related::default(), now());
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "{text:?}"
    );
}
