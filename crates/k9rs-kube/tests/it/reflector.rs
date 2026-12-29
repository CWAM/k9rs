//! Offline tests of the shared watch manager against the fake API server.

#![expect(
    clippy::pedantic,
    reason = "test code: pedantic lints don't fit fixtures and assertions"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::common::{is_init_done, names, pod, recv_until};
use k9rs_core::{ConnState, Gvr, Scope, WatchEvent};
use k9rs_kube::{ReflectorConfig, ReflectorManager};
use k9rs_testkit::fake_api::{FakeServer, Reply, bookmark, mock_client, watch_event};
use serde_json::json;

fn manager(grace_ms: u64) -> (ReflectorManager, k9rs_testkit::fake_api::Handle) {
    let (client, handle) = mock_client();
    let cfg = ReflectorConfig {
        grace_period: Duration::from_millis(grace_ms),
        ..ReflectorConfig::default()
    };
    (ReflectorManager::new(client, cfg), handle)
}

#[tokio::test]
async fn shares_one_watch_and_serves_snapshot_without_relisting() {
    let (mgr, handle) = manager(30_000);
    let watches = Arc::new(Mutex::new(0));
    let w = Arc::clone(&watches);
    let server = FakeServer::spawn(handle, move |req| {
        assert_eq!(req.path, "/api/v1/pods");
        if !req.is_watch() {
            return Reply::list(vec![pod("a", "p1", "5"), pod("a", "p2", "6")], "10");
        }
        let mut n = w.lock().unwrap();
        *n += 1;
        if *n == 1 {
            Reply::Watch(vec![
                watch_event("ADDED", pod("a", "p3", "11")),
                watch_event("MODIFIED", pod("a", "p1", "12")),
                bookmark("13"),
                watch_event("DELETED", pod("a", "p2", "14")),
            ])
        } else {
            Reply::Hang
        }
    });

    let mut s1 = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    let seen = recv_until(&mut s1, |e| matches!(e, WatchEvent::Delete(_))).await;
    assert!(seen.contains(&WatchEvent::Status(ConnState::Live)));
    let init: Vec<_> = seen
        .iter()
        .take_while(|e| !is_init_done(e))
        .cloned()
        .collect();
    assert_eq!(names(&init), ["p1", "p2"]);
    assert!(
        matches!(seen.iter().find(|e| matches!(e, WatchEvent::Apply(_))), Some(WatchEvent::Apply(o)) if o["metadata"]["name"] == "p3")
    );

    // A second subscriber gets the current store (p1, p3) as its snapshot.
    let mut s2 = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    let snap = recv_until(&mut s2, is_init_done).await;
    assert_eq!(names(&snap), ["p1", "p3"]);
    assert_eq!(server.count_lists("/api/v1/pods"), 1, "no second list call");
    assert_eq!(mgr.watch_count(), 1);
    assert_eq!(mgr.subscriber_count(), 2);
    assert_eq!(
        mgr.snapshot(&Gvr::pods(), &Scope::AllNamespaces)
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn namespace_subscriber_filters_cluster_wide_watch() {
    let (mgr, handle) = manager(30_000);
    let server = FakeServer::spawn(handle, |req| {
        if req.is_watch() {
            Reply::Hang
        } else {
            Reply::list(vec![pod("one", "a", "1"), pod("two", "b", "2")], "3")
        }
    });
    let mut ns = mgr.subscribe(&Gvr::pods(), &Scope::Namespace("one".into()));
    let seen = recv_until(&mut ns, is_init_done).await;
    assert_eq!(names(&seen), ["a"]);
    // A different namespace reuses the same cluster-wide watch.
    let mut other = mgr.subscribe(&Gvr::pods(), &Scope::Namespace("two".into()));
    let seen = recv_until(&mut other, is_init_done).await;
    assert_eq!(names(&seen), ["b"]);
    assert_eq!(mgr.watch_count(), 1);
    assert_eq!(server.count_lists("/api/v1/pods"), 1);
}

/// A watch resumed on a quiet resource sends nothing: a list shows that the
/// server answers again.
#[tokio::test]
async fn a_quiet_watch_is_live_again_after_an_error() {
    let (client, handle) = mock_client();
    let cfg = ReflectorConfig {
        recovery_quiet: Duration::from_millis(100),
        ..ReflectorConfig::default()
    };
    let mgr = ReflectorManager::new(client, cfg);
    let mut watches = 0;
    let server = FakeServer::spawn(handle, move |req| {
        if !req.is_watch() {
            return Reply::list(vec![pod("a", "p1", "5")], "10");
        }
        watches += 1;
        match watches {
            1 => Reply::status(500, "InternalError", "a blip"),
            _ => Reply::Hang,
        }
    });
    let mut sub = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    let reconnecting =
        |e: &WatchEvent| matches!(e, WatchEvent::Status(ConnState::Reconnecting { .. }));
    recv_until(&mut sub, reconnecting).await;
    let seen = recv_until(&mut sub, is_init_done).await;
    assert!(seen.contains(&WatchEvent::Status(ConnState::Live)));
    assert_eq!(server.count_lists("/api/v1/pods"), 2);
}

#[tokio::test]
async fn silence_alone_does_not_make_a_failed_watch_live() {
    let (client, handle) = mock_client();
    let cfg = ReflectorConfig {
        recovery_quiet: Duration::from_millis(100),
        ..ReflectorConfig::default()
    };
    let mgr = ReflectorManager::new(client, cfg);
    let (mut lists, mut watches) = (0, 0);
    let server = FakeServer::spawn(handle, move |req| {
        if req.is_watch() {
            watches += 1;
            return match watches {
                1 => Reply::status(500, "InternalError", "a blip"),
                _ => Reply::Hang,
            };
        }
        // The server takes longer than any silence to answer again.
        lists += 1;
        match lists {
            1 => Reply::list(vec![pod("a", "p1", "5")], "10"),
            _ => Reply::Hang,
        }
    });
    let mut sub = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    recv_until(&mut sub, |e| {
        matches!(e, WatchEvent::Status(ConnState::Reconnecting { .. }))
    })
    .await;
    // The retry is due after 1.6 s at the latest, the list 100 ms of silence
    // later; long after both nothing claims to be live.
    let more = tokio::time::timeout(Duration::from_secs(4), sub.recv()).await;
    assert!(more.is_err(), "{more:?}");
    assert_eq!(server.count_lists("/api/v1/pods"), 2, "asked once");
}

#[tokio::test]
async fn gone_triggers_relist() {
    let (mgr, handle) = manager(30_000);
    let state = Arc::new(Mutex::new((0, 0))); // (lists, watches)
    let st = Arc::clone(&state);
    let server = FakeServer::spawn(handle, move |req| {
        let mut s = st.lock().unwrap();
        if !req.is_watch() {
            s.0 += 1;
            let items = if s.0 == 1 {
                vec![pod("d", "old", "1")]
            } else {
                vec![pod("d", "new", "20")]
            };
            return Reply::list(items, &format!("{}", s.0 * 10));
        }
        s.1 += 1;
        if s.1 == 1 {
            Reply::Watch(vec![
                json!({"type":"ERROR","object":{"kind":"Status","apiVersion":"v1",
                "status":"Failure","reason":"Expired","message":"too old resource version","code":410}}),
            ])
        } else {
            Reply::Hang
        }
    });
    let mut sub = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    let first = recv_until(&mut sub, is_init_done).await;
    assert_eq!(names(&first), ["old"]);
    let second = recv_until(&mut sub, is_init_done).await;
    assert_eq!(names(&second), ["new"], "relist replaces the rows");
    assert!(second.contains(&WatchEvent::Init));
    assert_eq!(server.count_lists("/api/v1/pods"), 2);
}

#[tokio::test]
async fn forbidden_cluster_wide_falls_back_to_namespace() {
    let (mgr, handle) = manager(30_000);
    let server = FakeServer::spawn(handle, |req| match (req.path.as_str(), req.is_watch()) {
        ("/api/v1/pods", _) => Reply::forbidden(),
        ("/api/v1/namespaces/team/pods", false) => Reply::list(vec![pod("team", "mine", "4")], "5"),
        ("/api/v1/namespaces/team/pods", true) => Reply::Hang,
        other => panic!("unexpected {other:?}"),
    });
    let mut sub = mgr.subscribe(&Gvr::pods(), &Scope::Namespace("team".into()));
    let seen = recv_until(&mut sub, is_init_done).await;
    assert_eq!(names(&seen), ["mine"]);
    assert_eq!(server.count_lists("/api/v1/pods"), 1);
    // The next namespaced subscriber goes straight to a namespaced watch.
    let _other = mgr.subscribe(&Gvr::pods(), &Scope::Namespace("team".into()));
    assert_eq!(mgr.watch_count(), 1);
    assert_eq!(server.count_lists("/api/v1/pods"), 1);

    // Someone who needs all namespaces is told it failed.
    let mut all = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    let seen = recv_until(&mut all, |e| {
        matches!(e, WatchEvent::Status(ConnState::Forbidden(_)))
    })
    .await;
    assert!(!seen.is_empty(), "no events seen");
}

#[tokio::test]
async fn watch_stays_warm_for_grace_period_then_stops() {
    let (mgr, handle) = manager(150);
    let server = FakeServer::spawn(handle, |req| {
        if req.is_watch() {
            Reply::Hang
        } else {
            Reply::list(vec![pod("a", "x", "1")], "2")
        }
    });
    let mut s = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    recv_until(&mut s, is_init_done).await;
    drop(s);
    assert_eq!(mgr.watch_count(), 1, "kept warm");
    // Re-subscribing within the grace period is instant and does not re-list.
    let mut s = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    let snap = recv_until(&mut s, is_init_done).await;
    assert_eq!(names(&snap), ["x"]);
    drop(s);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(mgr.watch_count(), 0, "stopped after grace");
    assert_eq!(server.count_lists("/api/v1/pods"), 1);
    // A new subscription starts a fresh watch.
    let mut s = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    recv_until(&mut s, is_init_done).await;
    assert_eq!(server.count_lists("/api/v1/pods"), 2);
}

#[tokio::test]
async fn metadata_and_selected_watches_are_not_shared_with_full_ones() {
    let (mgr, handle) = manager(30_000);
    let server = FakeServer::spawn(handle, |req| {
        if req.is_watch() {
            Reply::Hang
        } else {
            Reply::list(
                vec![json!({"metadata":{"name":"s1","namespace":"a","resourceVersion":"1"}})],
                "2",
            )
        }
    });
    let mut sub = mgr.subscribe_metadata(&Gvr::secrets(), &Scope::AllNamespaces);
    let seen = recv_until(&mut sub, is_init_done).await;
    assert_eq!(names(&seen), ["s1"]);
    let list = &server.requests()[0];
    assert!(
        list.accept
            .as_deref()
            .unwrap_or_default()
            .contains("PartialObjectMetadata"),
        "accept: {:?}",
        list.accept
    );
    // Full and metadata watches are separate.
    let _full = mgr.subscribe(&Gvr::secrets(), &Scope::AllNamespaces);
    assert_eq!(mgr.watch_count(), 2);

    // A selected watch filters on the server, and never serves those who want everything.
    let mut selected =
        mgr.subscribe_metadata_selected(&Gvr::secrets(), &Scope::AllNamespaces, "owner=helm");
    recv_until(&mut selected, is_init_done).await;
    assert_eq!(mgr.watch_count(), 3);
    assert!(
        server
            .requests()
            .iter()
            .any(|r| r.query_param("labelSelector") == Some("owner%3Dhelm"))
    );
}

#[tokio::test]
async fn api_errors_report_reconnecting() {
    let (mgr, handle) = manager(30_000);
    let _server = FakeServer::spawn(handle, |_| Reply::status(500, "InternalError", "boom"));
    let mut sub = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    recv_until(&mut sub, |e| {
        matches!(
            e,
            WatchEvent::Status(ConnState::Reconnecting { attempt: 1 })
        )
    })
    .await;
}

#[tokio::test]
async fn shared_receiver_hands_out_the_stored_objects() {
    use k9rs_kube::SharedEvent;

    let (mgr, handle) = manager(30_000);
    let _server = FakeServer::spawn(handle, |req| {
        if req.is_watch() {
            Reply::Watch(vec![watch_event("ADDED", pod("a", "p2", "11"))])
        } else {
            Reply::list(vec![pod("a", "p1", "5")], "10")
        }
    });
    let mut sub = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    let mut objects = Vec::new();
    while objects.len() < 2 {
        let ev = tokio::time::timeout(Duration::from_secs(10), sub.recv_shared())
            .await
            .expect("event")
            .expect("open");
        if let SharedEvent::InitApply(o) | SharedEvent::Apply(o) = ev {
            objects.push(o);
        }
    }
    let stored = mgr
        .snapshot(&Gvr::pods(), &Scope::AllNamespaces)
        .expect("synced");
    assert_eq!(stored.len(), 2);
    for o in &objects {
        assert!(
            o.value()["metadata"]["name"].is_string(),
            "not a stub: {o:?}"
        );
        assert!(stored.iter().any(|s| Arc::ptr_eq(s, o)), "a copy of {o:?}");
    }
}

#[tokio::test]
async fn rbac_that_cannot_be_watched_expires_answers_and_reports_periodically() {
    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, |req| {
        if req.path.ends_with("/selfsubjectaccessreviews") {
            return Reply::Json(
                201,
                json!({"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview",
                    "metadata":{},"spec":{},"status":{"allowed":true}}),
            );
        }
        Reply::forbidden()
    });
    let mgr = ReflectorManager::new(client.clone(), ReflectorConfig::default());
    let access = Arc::new(k9rs_kube::AccessCache::new(client));
    let every = Duration::from_millis(50);
    let mut watcher = k9rs_kube::watch_permissions(&mgr, access, every);
    for _ in 0..2 {
        let reported = tokio::time::timeout(Duration::from_secs(5), watcher.changed()).await;
        assert_eq!(reported, Ok(true));
    }
}

#[tokio::test]
async fn a_lagging_shared_subscriber_gets_one_upsert_per_object_with_the_latest_version() {
    use k9rs_kube::SharedEvent;
    let (mgr, handle) = manager(30_000);
    let watches = Mutex::new(0);
    let _server = FakeServer::spawn(handle, move |req| {
        if !req.is_watch() {
            return Reply::list(vec![pod("a", "p1", "1"), pod("a", "p2", "2")], "10");
        }
        // The changes happen once; later watches stay silent.
        let mut n = watches.lock().unwrap();
        *n += 1;
        if *n > 1 {
            return Reply::Hang;
        }
        Reply::Watch(vec![
            watch_event("MODIFIED", pod("a", "p1", "11")),
            watch_event("MODIFIED", pod("a", "p1", "12")),
            // Deleted and created again: announced again, after the deletion.
            watch_event("MODIFIED", pod("a", "p2", "13")),
            watch_event("DELETED", pod("a", "p2", "14")),
            watch_event("ADDED", pod("a", "p2", "15")),
            watch_event("MODIFIED", pod("a", "p1", "16")),
            watch_event("ADDED", pod("a", "last", "17")),
        ])
    });
    let mut sub = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    while sub.recv_shared().await != Some(SharedEvent::InitDone) {}
    // Do not read until the reflector has taken in every change.
    let stored = || mgr.snapshot(&Gvr::pods(), &Scope::AllNamespaces);
    tokio::time::timeout(Duration::from_secs(5), async {
        while stored().is_none_or(|s| s.len() < 3) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let mut seen = Vec::new();
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(200), sub.recv_shared()).await
    {
        let (kind, obj) = match &ev {
            SharedEvent::Apply(o) => ("apply", o.value()),
            SharedEvent::Delete(o) => ("delete", o.clone()),
            SharedEvent::Status(_) => continue,
            other => panic!("unexpected {other:?}"),
        };
        let text = |p: &str| obj.pointer(p).and_then(|v| v.as_str()).unwrap().to_owned();
        seen.push(format!(
            "{kind} {} {}",
            text("/metadata/name"),
            text("/metadata/resourceVersion")
        ));
    }
    assert_eq!(
        seen,
        [
            "apply p1 16",
            "apply p2 15",
            "delete p2 14",
            "apply p2 15",
            "apply last 17",
        ]
    );
}

#[tokio::test]
async fn a_late_snapshot_queues_the_stored_objects_not_copies() {
    let (mgr, handle) = manager(30_000);
    let _server = FakeServer::spawn(handle, |req| {
        if req.is_watch() {
            Reply::Hang
        } else {
            Reply::list(vec![pod("a", "p1", "5")], "10")
        }
    });
    let mut first = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    recv_until(&mut first, is_init_done).await;
    let stored = || {
        mgr.snapshot(&Gvr::pods(), &Scope::AllNamespaces)
            .expect("synced")
            .remove(0)
    };
    let before = Arc::strong_count(&stored());
    // Not read yet: what is queued for it is the object in the store itself,
    // which nothing had to parse under the manager's lock.
    let _late = mgr.subscribe(&Gvr::pods(), &Scope::AllNamespaces);
    assert_eq!(Arc::strong_count(&stored()), before + 1);
}

#[tokio::test]
async fn rbac_churn_is_reported_at_most_once_per_gap() {
    let (client, handle) = mock_client();
    let role = |name: &str, rv: &str| {
        json!({"apiVersion":"rbac.authorization.k8s.io/v1","kind":"Role",
            "metadata":{"name":name,"namespace":"a","resourceVersion":rv}})
    };
    let watches = Mutex::new(0);
    let _server = FakeServer::spawn(handle, move |req| {
        if !req.is_watch() {
            return Reply::list(vec![], "1");
        }
        if !req.path.ends_with("/roles") {
            return Reply::Hang;
        }
        // One change per watch, each watch ending at once: constant churn.
        let mut n = watches.lock().unwrap();
        *n += 1;
        Reply::Watch(vec![watch_event("ADDED", role(&format!("r{n}"), "2"))])
    });
    let mgr = ReflectorManager::new(client.clone(), ReflectorConfig::default());
    let access = Arc::new(k9rs_kube::AccessCache::new(client));
    // The gap is 10 s, or the (here shorter) interval of unwatched kinds.
    let gap = Duration::from_secs(2);
    let mut watcher = k9rs_kube::watch_permissions(&mgr, access, gap);
    let limit = Duration::from_secs(20);
    let report = tokio::time::timeout(limit, watcher.changed()).await;
    assert_eq!(report, Ok(true));
    let first = std::time::Instant::now();
    let report = tokio::time::timeout(limit, watcher.changed()).await;
    assert_eq!(report, Ok(true));
    assert!(first.elapsed() >= gap * 9 / 10, "{:?}", first.elapsed());
}
