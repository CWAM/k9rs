use k9rs_core::{Gvr, Related, Timestamp};
use serde_json::{Value, json};

use super::{Finding, Level, diagnose};

fn now() -> Timestamp {
    "2026-03-01T12:00:00Z".parse().expect("timestamp")
}

fn lines(found: &[Finding]) -> String {
    found
        .iter()
        .map(|f| {
            let pad = "  ".repeat(usize::from(f.indent));
            let to = if f.target.is_some() { " →" } else { "" };
            format!("{pad}[{:?}] {}{to}", f.level, f.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn has(found: &[Finding], level: Level, needle: &str) -> bool {
    found
        .iter()
        .any(|f| f.level == level && f.text.contains(needle))
}

fn pod(name: &str, containers: &Value, statuses: &Value) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}"),
                     "labels": {"app": "web"}},
        "spec": {"nodeName": "node-1", "containers": containers},
        "status": {
            "phase": "Running",
            "conditions": [{"type": "Ready", "status": "False", "reason": "ContainersNotReady"}],
            "containerStatuses": statuses,
        }
    })
}

fn healthy_pod(name: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop", "labels": {"app": "web"}},
        "spec": {"containers": [{"name": "app", "ports": [{"containerPort": 8080, "name": "http"}]}]},
        "status": {
            "phase": "Running",
            "conditions": [{"type": "Ready", "status": "True"}],
            "containerStatuses": [{"name": "app", "ready": true, "restartCount": 0,
                                   "state": {"running": {"startedAt": "2026-03-01T11:00:00Z"}}}],
        }
    })
}

fn crashing_pod(name: &str) -> Value {
    pod(
        name,
        &json!([{"name": "app"}]),
        &json!([{
            "name": "app", "ready": false, "restartCount": 7,
            "state": {"waiting": {"reason": "CrashLoopBackOff",
                                  "message": "back-off 5m0s restarting failed container=app"}},
            "lastState": {"terminated": {"reason": "Error", "exitCode": 1,
                                         "finishedAt": "2026-03-01T11:55:00Z"}},
        }]),
    )
}

#[test]
fn crash_loop_is_critical_with_the_last_exit() {
    let found = diagnose(
        &Gvr::pods(),
        &crashing_pod("web-1"),
        &Related::default(),
        now(),
    );
    let text = lines(&found);
    assert_eq!(found[0].level, Level::Critical, "{text}");
    assert!(found[0].text.contains("CrashLoopBackOff"), "{text}");
    assert!(
        has(
            &found,
            Level::Critical,
            "app: CrashLoopBackOff, restarted 7 times"
        ),
        "{text}"
    );
    assert!(has(&found, Level::Evidence, "back-off 5m0s"), "{text}");
    assert!(
        has(
            &found,
            Level::Info,
            "last exit: Error (exit code 1), 5m ago"
        ),
        "{text}"
    );
}

#[test]
fn image_pull_back_off_shows_the_puller_message() {
    let p = pod(
        "web-2",
        &json!([{"name": "app", "image": "registry.example/web:nope"}]),
        &json!([{
            "name": "app", "ready": false, "restartCount": 0,
            "state": {"waiting": {"reason": "ImagePullBackOff",
                                  "message": "Back-off pulling image \"registry.example/web:nope\""}},
        }]),
    );
    let found = diagnose(&Gvr::pods(), &p, &Related::default(), now());
    let text = lines(&found);
    assert!(
        has(&found, Level::Critical, "app: ImagePullBackOff"),
        "{text}"
    );
    assert!(
        has(&found, Level::Evidence, "Back-off pulling image"),
        "{text}"
    );
}

#[test]
fn oom_killed_names_the_memory_limit() {
    let p = pod(
        "web-3",
        &json!([{"name": "app", "resources": {"limits": {"memory": "128Mi"}}}]),
        &json!([{
            "name": "app", "ready": false, "restartCount": 2,
            "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137,
                                         "finishedAt": "2026-03-01T11:59:00Z"}},
        }]),
    );
    let found = diagnose(&Gvr::pods(), &p, &Related::default(), now());
    let text = lines(&found);
    assert!(
        has(
            &found,
            Level::Critical,
            "last exit: OOMKilled (exit code 137)"
        ),
        "{text}"
    );
    assert!(
        has(&found, Level::Warn, "more memory than its limit of 128Mi"),
        "{text}"
    );
}

#[test]
fn unschedulable_pod_quotes_the_scheduler() {
    let p = json!({
        "kind": "Pod",
        "metadata": {"name": "pending", "namespace": "shop"},
        "spec": {"containers": [{"name": "app"}]},
        "status": {
            "phase": "Pending",
            "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                            "message": "0/3 nodes are available: 3 Insufficient cpu."}],
        }
    });
    let related = Related {
        events: vec![json!({
            "type": "Warning", "reason": "FailedScheduling",
            "message": "0/3 nodes are available: 3 Insufficient cpu. preemption: 0/3 nodes",
            "lastTimestamp": "2026-03-01T11:58:00Z", "count": 4,
        })],
        ..Related::default()
    };
    let found = diagnose(&Gvr::pods(), &p, &related, now());
    let text = lines(&found);
    assert!(
        has(
            &found,
            Level::Critical,
            "not scheduled — Unschedulable: 0/3 nodes"
        ),
        "{text}"
    );
    assert!(
        has(
            &found,
            Level::Evidence,
            "scheduler: 0/3 nodes are available"
        ),
        "{text}"
    );
    assert!(
        has(&found, Level::Evidence, "2m ago  FailedScheduling"),
        "{text}"
    );
    assert!(has(&found, Level::Evidence, "(×4)"), "{text}");
}

#[test]
fn healthy_pod_is_one_good_line() {
    let found = diagnose(
        &Gvr::pods(),
        &healthy_pod("web-0"),
        &Related::default(),
        now(),
    );
    assert_eq!(found.len(), 1, "{}", lines(&found));
    assert_eq!(found[0].level, Level::Good);
    assert_eq!(found[0].text, "Pod web-0 is healthy (1/1 ready)");
}

fn deployment(ready: i64) -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "generation": 3},
        "spec": {"replicas": 3, "selector": {"matchLabels": {"app": "web"}}},
        "status": {
            "observedGeneration": 3, "replicas": 3, "updatedReplicas": 3,
            "readyReplicas": ready, "availableReplicas": ready,
            "conditions": [{"type": "Available", "status": if ready == 3 { "True" } else { "False" },
                            "reason": "MinimumReplicasUnavailable"}],
        }
    })
}

#[test]
fn deployment_lists_its_blocking_pods_with_their_problems() {
    let related = Related {
        pods: Some(vec![healthy_pod("web-0"), crashing_pod("web-1")]),
        ..Related::default()
    };
    let found = diagnose(&Gvr::deployments(), &deployment(2), &related, now());
    let text = lines(&found);
    assert_eq!(found[0].level, Level::Critical, "{text}");
    assert!(
        has(
            &found,
            Level::Warn,
            "desired 3, updated 3, ready 2, available 2"
        ),
        "{text}"
    );
    let pod = found
        .iter()
        .find(|f| f.text.starts_with("web-1"))
        .expect(&text);
    let target = pod.target.as_ref().expect("a pod line leads to the pod");
    assert_eq!(
        (target.gvr.resource.as_str(), target.name.as_str()),
        ("pods", "web-1")
    );
    assert_eq!(target.namespace.as_deref(), Some("shop"));
    assert!(
        has(&found, Level::Critical, "app: CrashLoopBackOff"),
        "{text}"
    );
    assert!(!found.iter().any(|f| f.text.starts_with("web-0")), "{text}");
}

#[test]
fn forbidden_pods_are_unknown_never_none() {
    let related = Related {
        pods_error: Some("forbidden".into()),
        ..Related::default()
    };
    let found = diagnose(&Gvr::deployments(), &deployment(2), &related, now());
    let text = lines(&found);
    assert!(
        has(&found, Level::Warn, "pods: unknown (forbidden)"),
        "{text}"
    );
    assert!(!text.contains("none"), "{text}");
}

#[test]
fn forbidden_events_are_unknown() {
    let related = Related {
        events_error: Some("forbidden".into()),
        ..Related::default()
    };
    let found = diagnose(&Gvr::pods(), &healthy_pod("web-0"), &related, now());
    assert!(
        has(&found, Level::Warn, "events: unknown (forbidden)"),
        "{}",
        lines(&found)
    );
}

#[test]
fn healthy_deployment_is_one_good_line() {
    let related = Related {
        pods: Some(vec![healthy_pod("web-0")]),
        ..Related::default()
    };
    let found = diagnose(&Gvr::deployments(), &deployment(3), &related, now());
    assert_eq!(found.len(), 1, "{}", lines(&found));
    assert_eq!(found[0].level, Level::Good);
}

fn service(target_port: &Value) -> Value {
    json!({
        "kind": "Service",
        "metadata": {"name": "web", "namespace": "shop"},
        "spec": {"type": "ClusterIP", "selector": {"app": "web"},
                 "ports": [{"port": 80, "protocol": "TCP", "targetPort": target_port}]},
    })
}

#[test]
fn selector_matching_no_pods_is_critical() {
    let related = Related {
        pods: Some(Vec::new()),
        endpoint_slices: Some(Vec::new()),
        ..Related::default()
    };
    let found = diagnose(
        &Gvr::core("v1", "services"),
        &service(&json!(8080)),
        &related,
        now(),
    );
    let text = lines(&found);
    assert!(
        has(&found, Level::Critical, "selector app=web matches no pods"),
        "{text}"
    );
    assert!(has(&found, Level::Critical, "no endpoints"), "{text}");
    assert_eq!(
        found[0].text, "Service web has no ready endpoints",
        "{text}"
    );
}

#[test]
fn named_target_port_no_pod_declares_is_critical() {
    let slice = json!({"endpoints": [{"addresses": ["10.0.0.1"], "conditions": {"ready": true}}]});
    let related = Related {
        pods: Some(vec![healthy_pod("web-0")]),
        endpoint_slices: Some(vec![slice]),
        ..Related::default()
    };
    let found = diagnose(
        &Gvr::core("v1", "services"),
        &service(&json!("metrics")),
        &related,
        now(),
    );
    let text = lines(&found);
    assert!(
        has(
            &found,
            Level::Critical,
            "targetPort \"metrics\" names no container port"
        ),
        "{text}"
    );
    // The name the pods do declare is fine.
    let found = diagnose(
        &Gvr::core("v1", "services"),
        &service(&json!("http")),
        &related,
        now(),
    );
    assert_eq!(found.len(), 1, "{}", lines(&found));
    assert_eq!(found[0].text, "Service web has 1 ready endpoint");
}

#[test]
fn failed_job_counts_its_backoff() {
    let job = json!({
        "kind": "Job",
        "metadata": {"name": "migrate", "namespace": "shop"},
        "spec": {"backoffLimit": 2},
        "status": {"failed": 3, "conditions": [{"type": "Failed", "status": "True",
                   "reason": "BackoffLimitExceeded", "message": "Job has reached the specified backoff limit"}]},
    });
    let failed = json!({
        "kind": "Pod",
        "metadata": {"name": "migrate-abc", "namespace": "shop"},
        "spec": {"containers": [{"name": "migrate"}]},
        "status": {"phase": "Failed", "containerStatuses": [{"name": "migrate", "ready": false,
                   "state": {"terminated": {"reason": "Error", "exitCode": 2}}}]},
    });
    let related = Related {
        pods: Some(vec![failed]),
        ..Related::default()
    };
    let found = diagnose(&Gvr::jobs(), &job, &related, now());
    let text = lines(&found);
    assert_eq!(found[0].level, Level::Critical, "{text}");
    assert!(found[0].text.contains("BackoffLimitExceeded"), "{text}");
    assert!(
        has(&found, Level::Critical, "3 of 2 failures used"),
        "{text}"
    );
    assert!(
        has(
            &found,
            Level::Critical,
            "migrate: terminated, Error (exit code 2)"
        ),
        "{text}"
    );
}

#[test]
fn cron_job_shows_its_newest_jobs() {
    let cron = json!({
        "kind": "CronJob",
        "metadata": {"name": "nightly", "namespace": "shop", "uid": "c1"},
        "spec": {"schedule": "0 3 * * *"},
        "status": {"lastScheduleTime": "2026-03-01T03:00:00Z"},
    });
    let job = |name: &str, created: &str, failed: bool| {
        let condition = if failed { "Failed" } else { "Complete" };
        json!({
            "metadata": {"name": name, "namespace": "shop", "creationTimestamp": created,
                         "ownerReferences": [{"kind": "CronJob", "name": "nightly", "uid": "c1"}]},
            "status": {"conditions": [{"type": condition, "status": "True"}]},
        })
    };
    let related = Related {
        jobs: Some(vec![
            job("nightly-1", "2026-02-28T03:00:00Z", false),
            job("nightly-2", "2026-03-01T03:00:00Z", true),
        ]),
        ..Related::default()
    };
    let found = diagnose(&Gvr::new("batch", "v1", "cronjobs"), &cron, &related, now());
    let text = lines(&found);
    assert_eq!(
        found[0].text, "CronJob nightly: the last run failed",
        "{text}"
    );
    assert!(
        has(&found, Level::Warn, "no successful run on record"),
        "{text}"
    );
    let first = found.iter().find(|f| f.target.is_some()).expect(&text);
    assert!(first.text.starts_with("nightly-2"), "{text}");
}

#[test]
fn cron_job_forbidden_jobs_are_unknown() {
    let cron = json!({"kind": "CronJob", "metadata": {"name": "nightly", "namespace": "shop"},
                      "spec": {"schedule": "0 3 * * *"}});
    let related = Related {
        jobs_error: Some("forbidden".into()),
        ..Related::default()
    };
    let found = diagnose(&Gvr::new("batch", "v1", "cronjobs"), &cron, &related, now());
    assert!(
        has(&found, Level::Warn, "jobs: unknown (forbidden)"),
        "{}",
        lines(&found)
    );
}

#[test]
fn unbound_claim_and_pending_resize() {
    let pvc = json!({
        "kind": "PersistentVolumeClaim",
        "metadata": {"name": "data", "namespace": "shop"},
        "spec": {"storageClassName": "fast"},
        "status": {"phase": "Pending"},
    });
    let found = diagnose(
        &Gvr::core("v1", "persistentvolumeclaims"),
        &pvc,
        &Related::default(),
        now(),
    );
    assert_eq!(found[0].level, Level::Critical, "{}", lines(&found));
    let bound = json!({
        "kind": "PersistentVolumeClaim",
        "metadata": {"name": "data", "namespace": "shop"},
        "spec": {"volumeName": "pv-1", "resources": {"requests": {"storage": "20Gi"}}},
        "status": {"phase": "Bound", "capacity": {"storage": "10Gi"}},
    });
    let user = json!({"metadata": {"name": "db-0", "namespace": "shop"},
                      "spec": {"volumes": [{"persistentVolumeClaim": {"claimName": "data"}}]},
                      "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}],
                                 "containerStatuses": [{"name": "db", "ready": true, "state": {"running": {}}}]}});
    let related = Related {
        pods: Some(vec![user]),
        ..Related::default()
    };
    let found = diagnose(
        &Gvr::core("v1", "persistentvolumeclaims"),
        &bound,
        &related,
        now(),
    );
    let text = lines(&found);
    assert!(
        has(
            &found,
            Level::Warn,
            "resize pending: 20Gi asked for, the volume has 10Gi"
        ),
        "{text}"
    );
}

#[test]
fn node_not_ready_and_cordoned() {
    let node = json!({
        "kind": "Node",
        "metadata": {"name": "node-1"},
        "spec": {"unschedulable": true, "taints": [
            {"key": "node.kubernetes.io/unschedulable", "effect": "NoSchedule"},
            {"key": "node.kubernetes.io/unreachable", "effect": "NoExecute"}]},
        "status": {"conditions": [
            {"type": "Ready", "status": "Unknown", "reason": "NodeStatusUnknown",
             "lastTransitionTime": "2026-03-01T11:00:00Z"},
            {"type": "MemoryPressure", "status": "True"}]},
    });
    let found = diagnose(&Gvr::nodes(), &node, &Related::default(), now());
    let text = lines(&found);
    assert_eq!(found[0].level, Level::Critical, "{text}");
    assert!(
        has(&found, Level::Critical, "the kubelet stopped reporting"),
        "{text}"
    );
    assert!(has(&found, Level::Warn, "MemoryPressure: True"), "{text}");
    assert!(has(&found, Level::Warn, "cordoned"), "{text}");
    assert!(
        has(
            &found,
            Level::Warn,
            "taint node.kubernetes.io/unreachable:NoExecute"
        ),
        "{text}"
    );
    assert!(
        !text.contains("taint node.kubernetes.io/unschedulable"),
        "{text}"
    );
}

#[test]
fn other_kinds_are_judged_by_their_conditions() {
    let cert = json!({
        "kind": "Widget",
        "metadata": {"name": "w", "namespace": "shop"},
        "status": {"conditions": [{"type": "Ready", "status": "False", "reason": "Pending",
                                   "message": "waiting\nfor the\tissuer"}]},
    });
    let gvr = Gvr::new("example.com", "v1", "widgets");
    let found = diagnose(&gvr, &cert, &Related::default(), now());
    let text = lines(&found);
    assert!(
        has(
            &found,
            Level::Critical,
            "not Ready — Pending: waiting for the issuer"
        ),
        "{text}"
    );
    let none = json!({"kind": "ConfigMap", "metadata": {"name": "c"}});
    let found = diagnose(
        &Gvr::core("v1", "configmaps"),
        &none,
        &Related::default(),
        now(),
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].level, Level::Info);
}

#[test]
fn warnings_are_newest_first_and_capped() {
    let events = (0..10)
        .map(|i| {
            json!({"type": "Warning", "reason": format!("R{i}"), "message": "m",
                   "lastTimestamp": format!("2026-03-01T11:{:02}:00Z", 40 + i)})
        })
        .chain([json!({"type": "Normal", "reason": "Pulled", "message": "ok"})])
        .collect();
    let related = Related {
        events,
        ..Related::default()
    };
    let found = diagnose(&Gvr::pods(), &healthy_pod("web-0"), &related, now());
    let evidence: Vec<&str> = found
        .iter()
        .filter(|f| f.level == Level::Evidence)
        .map(|f| f.text.as_str())
        .collect();
    assert_eq!(evidence.len(), super::MAX_EVENTS);
    assert!(evidence[0].contains("R9"), "{evidence:?}");
    assert!(!found.iter().any(|f| f.text.contains("Pulled")));
}
