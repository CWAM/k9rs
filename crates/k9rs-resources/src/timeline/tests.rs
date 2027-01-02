use k9rs_core::{Gvr, PackedObject, Timestamp};
use serde_json::{Value, json};

use super::{
    Change, Level, MAX_OBJECTS, MAX_PER_OBJECT, Snapshot, Timeline, TimelineKey, change, deletion,
    transitions,
};

fn at(s: &str) -> Timestamp {
    s.parse().expect("timestamp")
}

fn started() -> Timestamp {
    at("2026-03-01T12:00:00Z")
}

fn packed(v: &Value) -> PackedObject {
    PackedObject::new(v).expect("an object")
}

fn snap(v: &Value) -> Snapshot {
    Snapshot::from_json(packed(v).json()).expect("decodes")
}

fn texts(gvr: &Gvr, a: &Value, b: &Value) -> Vec<(Level, String)> {
    transitions(gvr, &snap(a), &snap(b))
}

fn pod(rv: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "web-1", "namespace": "shop", "uid": "u1", "resourceVersion": rv,
                     "creationTimestamp": "2026-03-01T11:00:00Z",
                     "managedFields": [{"manager": "kubelet"}]},
        "spec": {"containers": [{"name": "app"}]},
        "status": {
            "phase": "Running",
            "conditions": [{"type": "Ready", "status": "True"}],
            "initContainerStatuses": [{"name": "setup", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}}],
            "containerStatuses": [{"name": "app", "ready": true, "restartCount": 0, "state": {"running": {}}}],
        }
    })
}

fn with(mut v: Value, ptr: &str, value: Value) -> Value {
    *v.pointer_mut(ptr).expect(ptr) = value;
    v
}

#[test]
fn bookkeeping_alone_is_not_news() {
    let a = pod("1");
    let b = with(
        pod("2"),
        "/metadata/managedFields",
        json!([{"manager": "other"}]),
    );
    assert_eq!(texts(&Gvr::pods(), &a, &b), []);
    assert!(change(&Gvr::pods(), Some(&packed(&a)), &packed(&b)).is_none());
    // The same version again (a second view, a resync) is skipped early.
    assert!(change(&Gvr::pods(), Some(&packed(&a)), &packed(&a)).is_none());
}

#[test]
fn pod_phase_ready_restarts_and_waiting() {
    let a = pod("1");
    let b = with(pod("2"), "/status/phase", json!("Failed"));
    assert_eq!(
        texts(&Gvr::pods(), &a, &b),
        [(Level::Critical, "phase Running → Failed".to_owned())]
    );

    let b = with(
        pod("2"),
        "/status/conditions",
        json!([{"type": "Ready", "status": "False", "reason": "ContainersNotReady"}]),
    );
    assert_eq!(
        texts(&Gvr::pods(), &a, &b),
        [(Level::Warn, "not Ready (ContainersNotReady)".to_owned())]
    );
    assert_eq!(
        texts(&Gvr::pods(), &b, &a),
        [(Level::Good, "Ready".to_owned())]
    );

    let b = with(
        pod("2"),
        "/status/containerStatuses/0",
        json!({
            "name": "app", "ready": false, "restartCount": 1,
            "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"reason": "OOMKilled"}},
        }),
    );
    assert_eq!(
        texts(&Gvr::pods(), &a, &b),
        [
            (
                Level::Warn,
                "container app restarted (OOMKilled), 1 restarts".to_owned()
            ),
            (
                Level::Critical,
                "container app waiting: CrashLoopBackOff".to_owned()
            ),
        ]
    );
    // Init containers and sidecars count too.
    let b = with(
        pod("2"),
        "/status/initContainerStatuses/0/restartCount",
        json!(2),
    );
    assert_eq!(
        texts(&Gvr::pods(), &a, &b),
        [(
            Level::Warn,
            "init container setup restarted, 2 restarts".to_owned()
        )]
    );
}

#[test]
fn starting_containers_are_not_news() {
    let a = with(pod("1"), "/status/containerStatuses/0/state", json!({}));
    let b = with(
        pod("2"),
        "/status/containerStatuses/0/state",
        json!({"waiting": {"reason": "ContainerCreating"}}),
    );
    assert_eq!(texts(&Gvr::pods(), &a, &b), []);
    let b = with(
        pod("2"),
        "/status/containerStatuses/0/state",
        json!({"waiting": {"reason": "PodInitializing"}}),
    );
    assert_eq!(texts(&Gvr::pods(), &a, &b), []);
}

#[test]
fn a_recreated_pod_is_not_a_restart() {
    let a = with(
        pod("1"),
        "/status/containerStatuses/0/restartCount",
        json!(4),
    );
    let b = with(
        with(pod("9"), "/metadata/uid", json!("u2")),
        "/status/containerStatuses/0/restartCount",
        json!(5),
    );
    let found = texts(&Gvr::pods(), &a, &b);
    assert_eq!(found, [(Level::Info, "recreated".to_owned())]);
}

fn deployment(rv: &str, generation: i64, ready: i64, available: &str) -> Value {
    json!({
        "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "uid": "d1", "resourceVersion": rv, "generation": generation},
        "spec": {"replicas": 3},
        "status": {"readyReplicas": ready, "conditions": [
            {"type": "Available", "status": available, "reason": "MinimumReplicasUnavailable"},
            {"type": "Progressing", "status": "True", "reason": "NewReplicaSetAvailable"}]},
    })
}

#[test]
#[expect(clippy::many_single_char_names, reason = "versions in order")]
fn workloads_report_generation_replicas_and_conditions() {
    let gvr = Gvr::deployments();
    let a = deployment("1", 1, 3, "True");
    let b = deployment("2", 2, 3, "True");
    assert_eq!(
        texts(&gvr, &a, &b),
        [(Level::Info, "spec changed (generation 2)".to_owned())]
    );
    let c = deployment("3", 2, 1, "False");
    assert_eq!(
        texts(&gvr, &b, &c),
        [
            (Level::Warn, "ready replicas 3 → 1 of 3".to_owned()),
            (
                Level::Critical,
                "not Available (MinimumReplicasUnavailable)".to_owned()
            ),
        ]
    );
    let d = with(
        deployment("4", 2, 1, "False"),
        "/status/conditions/1",
        json!(
        {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded"}),
    );
    assert_eq!(
        texts(&gvr, &c, &d),
        [(
            Level::Critical,
            "not Progressing (ProgressDeadlineExceeded)".to_owned()
        )]
    );
    let e = deployment("5", 2, 3, "True");
    assert_eq!(
        texts(&gvr, &c, &e)[0],
        (Level::Good, "ready replicas 1 → 3 of 3".to_owned())
    );
}

#[test]
fn ready_of_other_kinds() {
    let gvr = Gvr::new("example.com", "v1", "widgets");
    let w = |rv: &str, status: &str| {
        json!({"metadata": {"name": "w", "uid": "w1", "resourceVersion": rv},
        "status": {"conditions": [{"type": "Ready", "status": status}]}})
    };
    assert_eq!(
        texts(&gvr, &w("1", "True"), &w("2", "False")),
        [(Level::Warn, "not Ready".to_owned())]
    );
    assert_eq!(
        texts(&gvr, &w("1", "False"), &w("2", "Unknown")),
        [(Level::Warn, "Ready is Unknown".to_owned())]
    );
}

fn record(t: &mut Timeline, c: Option<Change>) -> bool {
    t.record(c.expect("a change"), at("2026-03-01T12:05:00Z"))
}

#[test]
fn created_only_after_recording_started() {
    let mut t = Timeline::new(started());
    let key = TimelineKey::new(&Gvr::pods(), Some("shop"), "web-1");
    // In the cluster before recording started: not news.
    let old = pod("1");
    assert!(!record(&mut t, change(&Gvr::pods(), None, &packed(&old))));
    let new = with(
        pod("1"),
        "/metadata/creationTimestamp",
        json!("2026-03-01T12:01:00Z"),
    );
    assert!(record(&mut t, change(&Gvr::pods(), None, &packed(&new))));
    let gone = deletion(&Gvr::pods(), &new);
    assert!(record(&mut t, gone));
    let entries = t.entries(&key);
    let said: Vec<(Level, &str)> = entries.iter().map(|e| (e.level, e.text.as_str())).collect();
    assert_eq!(said, [(Level::Warn, "deleted"), (Level::Info, "created")]);
}

#[test]
#[expect(clippy::many_single_char_names, reason = "versions in order")]
fn two_views_record_a_change_once() {
    let mut t = Timeline::new(started());
    let a = packed(&pod("1"));
    let b = packed(&with(pod("2"), "/status/phase", json!("Failed")));
    let c = packed(&with(pod("3"), "/status/phase", json!("Running")));
    assert!(record(&mut t, change(&Gvr::pods(), Some(&a), &b)));
    assert!(record(&mut t, change(&Gvr::pods(), Some(&b), &c)));
    // The second view lags behind and sees the same versions.
    assert!(!record(&mut t, change(&Gvr::pods(), Some(&a), &b)));
    assert!(!record(&mut t, change(&Gvr::pods(), Some(&b), &c)));
    let key = TimelineKey::new(&Gvr::pods(), Some("shop"), "web-1");
    assert_eq!(t.entries(&key).len(), 2);
    let v = t.version();
    assert!(!record(&mut t, change(&Gvr::pods(), Some(&a), &b)));
    assert_eq!(t.version(), v, "nothing recorded, nothing to redraw");
}

#[test]
fn bounds_drop_the_oldest() {
    let mut t = Timeline::new(started());
    let gvr = Gvr::new("example.com", "v1", "widgets");
    let w = |name: &str, rv: usize| {
        let status = if rv.is_multiple_of(2) {
            "True"
        } else {
            "False"
        };
        packed(
            &json!({"metadata": {"name": name, "uid": name, "resourceVersion": rv.to_string()},
                        "status": {"conditions": [{"type": "Ready", "status": status}]}}),
        )
    };
    for rv in 1..=MAX_PER_OBJECT + 10 {
        record(&mut t, change(&gvr, Some(&w("w", rv - 1)), &w("w", rv)));
    }
    let key = |name: &str| TimelineKey::new(&gvr, None, name);
    let entries = t.entries(&key("w"));
    assert_eq!(entries.len(), MAX_PER_OBJECT);
    // Newest first.
    assert_eq!(entries[0].text, "Ready");

    for i in 0..MAX_OBJECTS {
        let name = format!("o{i}");
        record(&mut t, change(&gvr, Some(&w(&name, 1)), &w(&name, 2)));
    }
    assert_eq!(t.len(), MAX_OBJECTS);
    // `w` changed least recently: it went first.
    assert_eq!(t.entries(&key("w")), []);
    // A change keeps an object: `o0` is touched, so `o1` goes next.
    record(&mut t, change(&gvr, Some(&w("o0", 2)), &w("o0", 3)));
    record(&mut t, change(&gvr, Some(&w("x", 1)), &w("x", 2)));
    assert_ne!(t.entries(&key("o0")), []);
    assert_eq!(t.entries(&key("o1")), []);
    assert_eq!(t.len(), MAX_OBJECTS);
}

#[test]
fn clearing_starts_over() {
    let mut t = Timeline::new(started());
    let a = packed(&pod("1"));
    let b = packed(&with(pod("2"), "/status/phase", json!("Failed")));
    record(&mut t, change(&Gvr::pods(), Some(&a), &b));
    assert!(!t.is_empty());
    let later = at("2026-03-01T13:00:00Z");
    t.clear(later);
    assert!(t.is_empty());
    assert_eq!(t.started(), later);
    // What was recorded before counts as news again in the new context.
    assert!(record(&mut t, change(&Gvr::pods(), Some(&a), &b)));
}
