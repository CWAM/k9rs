//! Wire-level tests of `k9rs_kube::ops` against the fake API server.

#![expect(
    clippy::needless_pass_by_value,
    clippy::match_same_arms,
    reason = "test code: fixtures are passed by value and match arms are kept explicit"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::Method;
use k8s_openapi::api::core::v1::Pod;
use k9rs_core::Gvr;
use k9rs_fakeapi::{FakeApi, Options};
use k9rs_kube::ops::{self, ApplyOpts, DeleteOpts, DrainEvent, DrainOpts, OpError, Propagation};
use k9rs_kube::{ClusterSession, Kubeconfigs};
use k9rs_testkit::fake_api::{FakeServer, RecordedRequest, Reply, mock_client};
use kube::Api;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn status_ok() -> Reply {
    Reply::ok(json!({"kind":"Status","apiVersion":"v1","metadata":{},"status":"Success"}))
}

fn obj(kind: &str, extra: Value) -> Value {
    let mut v = json!({"apiVersion":"v1","kind":kind,"metadata":{"name":"x","namespace":"ns"}});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

#[tokio::test]
async fn delete_sends_options_in_body() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| status_ok());
    let opts = DeleteOpts {
        propagation: Propagation::Foreground,
        grace_period: Some(30),
        force: false,
        uid: None,
    };
    let out = ops::delete(&client, &Gvr::deployments(), Some("ns"), "web", opts)
        .await
        .unwrap();
    assert_eq!(out.message, "Deleted deployments ns/web");
    assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    let r = &server.requests()[0];
    assert_eq!(r.method, Method::DELETE);
    assert_eq!(r.path, "/apis/apps/v1/namespaces/ns/deployments/web");
    let body = r.json_body().unwrap();
    assert_eq!(body["propagationPolicy"], "Foreground");
    assert_eq!(body["gracePeriodSeconds"], 30);
}

#[tokio::test]
async fn force_delete_and_kill_are_grace_zero_and_errors_are_typed() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| status_ok());
    let opts = DeleteOpts {
        force: true,
        grace_period: Some(30),
        ..DeleteOpts::default()
    };
    let out = ops::delete(&client, &Gvr::pods(), Some("ns"), "p", opts)
        .await
        .unwrap();
    assert_eq!(out.warnings.len(), 1);
    let body = server.requests()[0].json_body().unwrap();
    assert_eq!(body["gracePeriodSeconds"], 0);
    assert_eq!(body["propagationPolicy"], "Background");
    let bad = DeleteOpts {
        grace_period: Some(-1),
        ..DeleteOpts::default()
    };
    assert!(matches!(
        ops::delete(&client, &Gvr::pods(), Some("ns"), "p", bad).await,
        Err(OpError::Invalid(_))
    ));
    assert_eq!(server.requests().len(), 1);

    let out = ops::kill(&client, "ns", "p", None).await.unwrap();
    assert_eq!(out.message, "Killed pod ns/p");
    let r = &server.requests()[1];
    assert_eq!(r.path, "/api/v1/namespaces/ns/pods/p");
    assert_eq!(r.json_body().unwrap()["gracePeriodSeconds"], 0);

    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, |_| Reply::forbidden());
    let opts = DeleteOpts::default();
    let err = ops::delete(&client, &Gvr::pods(), Some("ns"), "p", opts)
        .await
        .unwrap_err();
    assert!(matches!(err, OpError::Forbidden(_)), "{err}");
}

#[tokio::test]
async fn scale_patches_scale_subresource() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| {
        Reply::ok(json!({"apiVersion":"autoscaling/v1","kind":"Scale",
            "metadata":{"name":"web"},"spec":{"replicas":3}}))
    });
    let out = ops::scale(&client, &Gvr::statefulsets(), Some("ns"), "web", 3)
        .await
        .unwrap();
    assert_eq!(out.message, "Scaled statefulsets ns/web to 3");
    let r = &server.requests()[0];
    assert_eq!(r.method, Method::PATCH);
    assert_eq!(r.path, "/apis/apps/v1/namespaces/ns/statefulsets/web/scale");
    assert_eq!(
        r.content_type.as_deref(),
        Some("application/merge-patch+json")
    );
    assert_eq!(r.json_body().unwrap(), json!({"spec":{"replicas":3}}));
    assert!(matches!(
        ops::scale(&client, &Gvr::statefulsets(), Some("ns"), "web", -1).await,
        Err(OpError::Invalid(_))
    ));
}

#[tokio::test]
async fn restart_stamps_template_annotation() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| Reply::ok(obj("Deployment", json!({}))));
    ops::restart(&client, &Gvr::deployments(), Some("ns"), "web")
        .await
        .unwrap();
    let r = &server.requests()[0];
    assert_eq!(r.method, Method::PATCH);
    assert_eq!(
        r.content_type.as_deref(),
        Some("application/merge-patch+json")
    );
    let ts = r.json_body().unwrap()["spec"]["template"]["metadata"]["annotations"]
        ["kubectl.kubernetes.io/restartedAt"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(ts.parse::<jiff::Timestamp>().is_ok(), "{ts}");
    assert!(matches!(
        ops::restart(&client, &Gvr::pods(), Some("ns"), "p").await,
        Err(OpError::Unsupported(_))
    ));
}

#[tokio::test]
async fn set_image_strategic_patch_and_unknown_container() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        if req.method == Method::GET {
            Reply::ok(obj(
                "Deployment",
                json!({"spec":{"template":{"spec":{
                "containers":[{"name":"app","image":"a:1"}],
                "initContainers":[{"name":"init","image":"i:1"}]}}}}),
            ))
        } else {
            Reply::ok(obj("Deployment", json!({})))
        }
    });
    let gvr = Gvr::deployments();
    ops::set_image(&client, &gvr, Some("ns"), "web", "init", "i:2")
        .await
        .unwrap();
    let patch = &server.matching(
        &Method::PATCH,
        "/apis/apps/v1/namespaces/ns/deployments/web",
    )[0];
    assert_eq!(
        patch.content_type.as_deref(),
        Some("application/strategic-merge-patch+json")
    );
    assert_eq!(
        patch.json_body().unwrap(),
        json!({"spec":{"template":{"spec":{"initContainers":[{"name":"init","image":"i:2"}]}}}})
    );
    let err = ops::set_image(&client, &gvr, Some("ns"), "web", "nope", "x")
        .await
        .unwrap_err();
    assert!(matches!(err, OpError::NotFound(_)));
    assert_eq!(
        server
            .matching(
                &Method::PATCH,
                "/apis/apps/v1/namespaces/ns/deployments/web"
            )
            .len(),
        1
    );
}

fn deployment_with_rev(rev: &str, image: &str) -> Value {
    json!({"apiVersion":"apps/v1","kind":"Deployment",
        "metadata":{"name":"web","namespace":"ns","uid":"dep-uid",
            "annotations":{"deployment.kubernetes.io/revision":rev}},
        "spec":{"selector":{"matchLabels":{"app":"web"}},
            "template":{"metadata":{"labels":{"app":"web"}},"spec":{"containers":[{"name":"c","image":image}]}}}})
}

fn rs(rev: &str, image: &str, uid: &str, replicas: i64) -> Value {
    json!({"apiVersion":"apps/v1","kind":"ReplicaSet",
        "metadata":{"name":format!("web-{rev}"),"namespace":"ns",
            "annotations":{"deployment.kubernetes.io/revision":rev},
            "ownerReferences":[{"kind":"Deployment","name":"web","uid":uid,"controller":true}]},
        "spec":{"template":{"metadata":{"labels":{"app":"web","pod-template-hash":format!("h{rev}")}},
            "spec":{"containers":[{"name":"c","image":image}]}}},
        "status":{"replicas":replicas}})
}

#[tokio::test]
async fn undo_deployment_json_patches_previous_template() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/apis/apps/v1/namespaces/ns/deployments/web") => {
                Reply::ok(deployment_with_rev("3", "v3"))
            }
            ("GET", "/apis/apps/v1/namespaces/ns/replicasets") => Reply::list(
                vec![
                    rs("1", "v1", "dep-uid", 0),
                    rs("3", "v3", "dep-uid", 2),
                    rs("2", "v2", "dep-uid", 0),
                    rs("9", "other", "someone-else", 0),
                ],
                "1",
            ),
            ("PATCH", _) => Reply::ok(deployment_with_rev("4", "v2")),
            _ => Reply::not_found(),
        }
    });
    let out = ops::undo_deployment(&client, "ns", "web", 0).await.unwrap();
    assert_eq!(out.message, "Rolled back deployment ns/web to revision 2");
    let list = &server.matching(&Method::GET, "/apis/apps/v1/namespaces/ns/replicasets")[0];
    assert_eq!(list.query_param("labelSelector"), Some("app%3Dweb"));
    let p = &server.matching(
        &Method::PATCH,
        "/apis/apps/v1/namespaces/ns/deployments/web",
    )[0];
    assert_eq!(
        p.content_type.as_deref(),
        Some("application/json-patch+json")
    );
    assert_eq!(
        p.json_body().unwrap(),
        json!([{"op":"replace","path":"/spec/template","value":{
            "metadata":{"labels":{"app":"web"}},
            "spec":{"containers":[{"name":"c","image":"v2"}]}}}])
    );
    // explicit revision
    ops::undo_deployment(&client, "ns", "web", 1).await.unwrap();
    // unknown revision
    assert!(matches!(
        ops::undo_deployment(&client, "ns", "web", 7).await,
        Err(OpError::NotFound(_))
    ));
}

#[tokio::test]
async fn rollback_replicaset_resolves_owner_and_refuses_active() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/apis/apps/v1/namespaces/ns/replicasets/web-1") => {
                Reply::ok(rs("1", "v1", "dep-uid", 0))
            }
            ("GET", "/apis/apps/v1/namespaces/ns/replicasets/web-3") => {
                Reply::ok(rs("3", "v3", "dep-uid", 2))
            }
            ("GET", "/apis/apps/v1/namespaces/ns/deployments/web") => {
                Reply::ok(deployment_with_rev("3", "v3"))
            }
            ("GET", "/apis/apps/v1/namespaces/ns/replicasets") => Reply::list(
                vec![rs("1", "v1", "dep-uid", 0), rs("3", "v3", "dep-uid", 2)],
                "1",
            ),
            ("PATCH", _) => Reply::ok(deployment_with_rev("4", "v1")),
            _ => Reply::not_found(),
        }
    });
    ops::rollback_replicaset(&client, "ns", "web-1")
        .await
        .unwrap();
    assert_eq!(
        server
            .matching(
                &Method::PATCH,
                "/apis/apps/v1/namespaces/ns/deployments/web"
            )
            .len(),
        1
    );
    assert!(matches!(
        ops::rollback_replicaset(&client, "ns", "web-3").await,
        Err(OpError::Precondition(_))
    ));
}

#[tokio::test]
async fn cronjob_trigger_creates_owned_job() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| {
        if req.method == Method::GET {
            Reply::ok(json!({"apiVersion":"batch/v1","kind":"CronJob",
                "metadata":{"name":"nightly","namespace":"ns","uid":"cj-uid"},
                "spec":{"schedule":"* * * * *","jobTemplate":{
                    "metadata":{"labels":{"l":"1"},"annotations":{"a":"b"}},
                    "spec":{"template":{"spec":{"containers":[{"name":"c","image":"i"}],"restartPolicy":"Never"}}}}}}))
        } else {
            Reply::ok(json!({"apiVersion":"batch/v1","kind":"Job","metadata":{"name":"j"}}))
        }
    });
    let out = ops::cronjob_trigger(&client, "ns", "nightly")
        .await
        .unwrap();
    let post = &server.matching(&Method::POST, "/apis/batch/v1/namespaces/ns/jobs")[0];
    let b = post.json_body().unwrap();
    let name = b["metadata"]["name"].as_str().unwrap();
    assert!(
        name.starts_with("nightly-manual-") && name.len() == "nightly-manual-".len() + 5,
        "{name}"
    );
    assert!(out.message.contains(name));
    assert_eq!(
        b["metadata"]["annotations"]["cronjob.kubernetes.io/instantiate"],
        "manual"
    );
    assert_eq!(b["metadata"]["annotations"]["a"], "b");
    assert_eq!(b["metadata"]["labels"]["l"], "1");
    let owner = &b["metadata"]["ownerReferences"][0];
    assert_eq!(owner["kind"], "CronJob");
    assert_eq!(owner["name"], "nightly");
    assert_eq!(owner["uid"], "cj-uid");
    assert_eq!(owner["apiVersion"], "batch/v1");
    assert_eq!(owner["controller"], true);
    assert_eq!(b["spec"]["template"]["spec"]["restartPolicy"], "Never");
}

#[tokio::test]
async fn cronjob_suspend_and_node_cordon_patches() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| Reply::ok(obj("CronJob", json!({}))));
    ops::cronjob_suspend(&client, "ns", "cj", true)
        .await
        .unwrap();
    ops::cordon(&client, "n1").await.unwrap();
    let out = ops::uncordon(&client, "n1").await.unwrap();
    assert_eq!(out.message, "Uncordoned node n1");
    let reqs = server.requests();
    assert_eq!(reqs[0].path, "/apis/batch/v1/namespaces/ns/cronjobs/cj");
    assert_eq!(
        reqs[0].json_body().unwrap(),
        json!({"spec":{"suspend":true}})
    );
    assert_eq!(reqs[1].path, "/api/v1/nodes/n1");
    assert_eq!(
        reqs[1].json_body().unwrap(),
        json!({"spec":{"unschedulable":true}})
    );
    assert_eq!(
        reqs[2].json_body().unwrap(),
        json!({"spec":{"unschedulable":false}})
    );
    assert_eq!(
        reqs[2].content_type.as_deref(),
        Some("application/merge-patch+json")
    );
}

fn pod(name: &str, extra: Value) -> Value {
    let mut p = json!({"apiVersion":"v1","kind":"Pod",
        "metadata":{"name":name,"namespace":"ns","uid":format!("uid-{name}"),
            "ownerReferences":[{"kind":"ReplicaSet","name":"rs","controller":true}]},
        "spec":{"nodeName":"n1"},"status":{"phase":"Running"}});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

fn never() -> CancellationToken {
    CancellationToken::new()
}

fn drain_opts() -> DrainOpts {
    DrainOpts {
        ignore_daemonsets: true,
        retry_interval: Duration::from_millis(5),
        timeout: Some(Duration::from_secs(5)),
        ..DrainOpts::default()
    }
}

#[tokio::test]
async fn drain_retries_429_skips_ds_and_mirror_and_reports_progress() {
    let (client, handle) = mock_client();
    let attempts = Arc::new(Mutex::new(0));
    let a2 = Arc::clone(&attempts);
    let server = FakeServer::spawn(handle, move |req: &RecordedRequest| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/v1/pods") => Reply::list(
                vec![
                    pod("app", json!({})),
                    pod(
                        "ds",
                        json!({"metadata":{"name":"ds","namespace":"ns",
                        "ownerReferences":[{"kind":"DaemonSet","name":"d","controller":true}]}}),
                    ),
                    pod(
                        "mirror",
                        json!({"metadata":{"name":"mirror","namespace":"ns",
                        "annotations":{"kubernetes.io/config.mirror":"abc"}}}),
                    ),
                ],
                "1",
            ),
            ("PATCH", "/api/v1/nodes/n1") => {
                Reply::ok(json!({"apiVersion":"v1","kind":"Node","metadata":{"name":"n1"}}))
            }
            ("POST", "/api/v1/namespaces/ns/pods/app/eviction") => {
                let mut n = a2.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    Reply::status(
                        429,
                        "TooManyRequests",
                        "Cannot evict pod as it would violate the pod's disruption budget.",
                    )
                } else {
                    status_ok()
                }
            }
            ("GET", "/api/v1/namespaces/ns/pods/app") => Reply::not_found(),
            _ => Reply::not_found(),
        }
    });
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let out = ops::drain(&client, "n1", &drain_opts(), &never(), Some(&tx))
        .await
        .unwrap();
    assert_eq!(out.message, "Drained node n1: 1 pod(s) evicted, 2 skipped");
    assert_eq!(*attempts.lock().unwrap(), 2);

    let list = &server.matching(&Method::GET, "/api/v1/pods")[0];
    assert_eq!(
        list.query_param("fieldSelector"),
        Some("spec.nodeName%3Dn1")
    );
    // only `app` is ever evicted
    let evictions: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.path.ends_with("/eviction"))
        .collect();
    assert_eq!(evictions.len(), 2);
    assert!(
        evictions
            .iter()
            .all(|r| r.path == "/api/v1/namespaces/ns/pods/app/eviction")
    );
    assert_eq!(evictions[0].json_body().unwrap()["metadata"]["name"], "app");

    drop(tx);
    let mut evs = Vec::new();
    while let Some(e) = rx.recv().await {
        evs.push(e);
    }
    assert_eq!(evs.first(), Some(&DrainEvent::Cordoned));
    assert!(evs.contains(&DrainEvent::Planned {
        evict: 1,
        skipped: 2
    }));
    assert!(evs.contains(&DrainEvent::Retrying("ns/app".into())));
    assert!(evs.contains(&DrainEvent::Evicted("ns/app".into())));
    assert!(evs.contains(&DrainEvent::Gone("ns/app".into())));
    assert_eq!(evs.last(), Some(&DrainEvent::Done));
    assert_eq!(
        evs.iter()
            .filter(|e| matches!(e, DrainEvent::Skipped { .. }))
            .count(),
        2
    );
}

#[tokio::test]
async fn drain_blocked_changes_nothing() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req| match req.path.as_str() {
        "/api/v1/pods" => Reply::list(
            vec![pod(
                "bare",
                json!({"metadata":{"name":"bare","namespace":"ns"}}),
            )],
            "1",
        ),
        _ => Reply::not_found(),
    });
    let err = ops::drain(&client, "n1", &drain_opts(), &never(), None)
        .await
        .unwrap_err();
    match err {
        OpError::DrainBlocked(v) => assert!(v[0].starts_with("ns/bare")),
        e => panic!("{e}"),
    }
    assert_eq!(server.requests().len(), 1, "only the list call");
}

#[tokio::test]
async fn drain_times_out_when_pdb_never_allows() {
    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/v1/pods") => Reply::list(vec![pod("app", json!({}))], "1"),
            ("PATCH", _) => {
                Reply::ok(json!({"apiVersion":"v1","kind":"Node","metadata":{"name":"n1"}}))
            }
            _ => Reply::status(429, "TooManyRequests", "pdb"),
        }
    });
    let opts = DrainOpts {
        timeout: Some(Duration::from_millis(40)),
        ..drain_opts()
    };
    let err = ops::drain(&client, "n1", &opts, &never(), None)
        .await
        .unwrap_err();
    match err {
        OpError::DrainIncomplete(v) => assert!(v[0].contains("timed out"), "{v:?}"),
        e => panic!("{e}"),
    }
}

const CM_YAML: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cm\n  namespace: ns\n  managedFields: []\ndata:\n  k: v\n";

#[tokio::test]
async fn apply_yaml_is_server_side_apply() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| Reply::ok(obj("ConfigMap", json!({}))));
    let out = ops::apply_yaml(
        &client,
        &Gvr::configmaps(),
        None,
        CM_YAML,
        &ApplyOpts::default(),
    )
    .await
    .unwrap();
    assert_eq!(out.message, "Applied configmaps ns/cm");
    let r = &server.requests()[0];
    assert_eq!(r.method, Method::PATCH);
    assert_eq!(r.path, "/api/v1/namespaces/ns/configmaps/cm");
    assert_eq!(
        r.content_type.as_deref(),
        Some("application/apply-patch+yaml")
    );
    assert_eq!(r.query_param("fieldManager"), Some("k9rs"));
    assert_eq!(r.query_param("force"), None);
    assert!(
        r.json_body().unwrap()["metadata"]
            .get("managedFields")
            .is_none()
    );

    let opts = ApplyOpts {
        field_manager: "me".into(),
        force_conflicts: true,
    };
    let out = ops::apply_yaml(&client, &Gvr::configmaps(), None, CM_YAML, &opts)
        .await
        .unwrap();
    assert_eq!(out.warnings.len(), 1);
    let r = &server.requests()[1];
    assert_eq!(r.query_param("fieldManager"), Some("me"));
    assert_eq!(r.query_param("force"), Some("true"));
}

#[tokio::test]
async fn apply_conflict_is_structured() {
    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, |_| {
        Reply::Json(
            409,
            json!({"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure",
            "message":"Apply failed with 2 conflicts","reason":"Conflict","code":409,
            "details":{"causes":[
                {"reason":"FieldManagerConflict","message":"conflict with \"kubectl\" using v1: .data.k","field":".data.k"},
                {"reason":"FieldManagerConflict","message":"conflict with \"helm\" using v1: .data.j","field":".data.j"}]}}),
        )
    });
    let err = ops::apply_yaml(
        &client,
        &Gvr::configmaps(),
        None,
        CM_YAML,
        &ApplyOpts::default(),
    )
    .await
    .unwrap_err();
    match err {
        OpError::FieldConflicts(c) => {
            assert_eq!(c.len(), 2);
            assert_eq!(
                (c[0].field.as_str(), c[0].manager.as_str()),
                (".data.k", "kubectl")
            );
            assert_eq!(c[1].manager, "helm");
        }
        e => panic!("{e}"),
    }

    // A 409 without field causes is a stale resourceVersion instead.
    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, |_| {
        Reply::status(
            409,
            "Conflict",
            "the object has been modified; please apply your changes to the latest version",
        )
    });
    let err = ops::apply_yaml(
        &client,
        &Gvr::configmaps(),
        None,
        CM_YAML,
        &ApplyOpts::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, OpError::Stale(_)), "{err}");
}

#[tokio::test]
async fn apply_rejects_bad_manifests_without_a_request() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| Reply::not_found());
    for bad in [
        "- a\n- b\n",
        "kind: ConfigMap\nmetadata:\n  name: x\n",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {}\n",
    ] {
        let r = ops::apply_yaml(
            &client,
            &Gvr::configmaps(),
            None,
            bad,
            &ApplyOpts::default(),
        )
        .await;
        assert!(matches!(r, Err(OpError::Invalid(_))), "{bad}");
    }
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn edit_save_sends_the_change_as_a_merge_patch() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| Reply::ok(obj("ConfigMap", json!({}))));
    let original = ops::edit_prepare(&json!({"apiVersion":"v1","kind":"ConfigMap",
        "metadata":{"name":"cm","namespace":"ns","resourceVersion":"5","managedFields":[{}],
            "labels":{"a":"1","b":"2"}},
        "data":{"k":"v","keep":"me"},"status":{}}));
    let edited = ops::edit_prepare(&json!({"apiVersion":"v1","kind":"ConfigMap",
        "metadata":{"name":"cm","namespace":"ns","resourceVersion":"5","labels":{"a":"1"}},
        "data":{"k":"changed","keep":"me"}}));
    let cm = Gvr::configmaps();
    let out = ops::edit_save(&client, &cm, Some("ns"), &original, &edited)
        .await
        .unwrap();
    assert_eq!(out.message, "Edited configmaps ns/cm");
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    assert_eq!(reqs[0].method.as_str(), "PATCH");
    assert_eq!(reqs[0].path, "/api/v1/namespaces/ns/configmaps/cm");
    assert_eq!(
        reqs[0].content_type.as_deref(),
        Some("application/merge-patch+json")
    );
    assert_eq!(reqs[0].query_param("fieldManager"), Some("k9rs-edit"));
    assert_eq!(
        reqs[0].json_body().unwrap(),
        json!({"metadata":{"labels":{"b":null},"resourceVersion":"5"},"data":{"k":"changed"}})
    );

    // no changes → no requests
    let out = ops::edit_save(&client, &cm, Some("ns"), &original, &original)
        .await
        .unwrap();
    assert!(out.message.starts_with("No changes"));
    assert_eq!(server.requests().len(), 1);
}

/// A `409` to a patch is the object having changed, not a field conflict.
#[tokio::test]
async fn edit_save_of_an_object_that_changed_is_stale() {
    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, |_| {
        Reply::status(409, "Conflict", "the object has been modified")
    });
    let original = ops::edit_prepare(&json!({"apiVersion":"v1","kind":"ConfigMap",
        "metadata":{"name":"cm","namespace":"ns","resourceVersion":"5"},"data":{"k":"v"}}));
    let edited = original.replace("k: v", "k: w");
    let cm = Gvr::configmaps();
    let err = ops::edit_save(&client, &cm, Some("ns"), &original, &edited)
        .await
        .unwrap_err();
    assert!(matches!(err, OpError::Stale(_)), "{err}");
}

#[tokio::test]
async fn a_cancelled_drain_stops_retrying_and_says_what_was_evicted() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, move |req: &RecordedRequest| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/v1/pods") => {
                Reply::list(vec![pod("done", json!({})), pod("blocked", json!({}))], "1")
            }
            ("PATCH", "/api/v1/nodes/n1") => {
                Reply::ok(json!({"apiVersion":"v1","kind":"Node","metadata":{"name":"n1"}}))
            }
            ("POST", "/api/v1/namespaces/ns/pods/done/eviction") => {
                Reply::ok(json!({"kind":"Status","apiVersion":"v1","status":"Success","code":201}))
            }
            // A PodDisruptionBudget that never lets go.
            ("POST", "/api/v1/namespaces/ns/pods/blocked/eviction") => {
                Reply::status(429, "TooManyRequests", "disruption budget")
            }
            // `done` is accepted but never goes away.
            ("GET", "/api/v1/namespaces/ns/pods/done") => Reply::ok(pod("done", json!({}))),
            _ => Reply::not_found(),
        }
    });
    let cancel = CancellationToken::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let opts = DrainOpts {
        timeout: None,
        retry_interval: Duration::from_millis(5),
        ..DrainOpts::default()
    };
    let flow = {
        let (client, cancel) = (client.clone(), cancel.clone());
        tokio::spawn(async move { ops::drain(&client, "n1", &opts, &cancel, Some(&tx)).await })
    };
    let (mut evicted, mut retrying) = (false, false);
    while !(evicted && retrying) {
        match rx.recv().await.expect("progress") {
            DrainEvent::Evicted(_) => evicted = true,
            DrainEvent::Retrying(_) => retrying = true,
            _ => {}
        }
    }
    cancel.cancel();
    let err = flow.await.unwrap().unwrap_err();
    match &err {
        OpError::DrainCancelled {
            cordoned,
            evicted,
            pending,
        } => {
            assert!(cordoned);
            assert_eq!(evicted, &["ns/done"]);
            assert_eq!(pending, &["ns/blocked"]);
        }
        other => panic!("{other:?}"),
    }
    assert!(
        err.to_string().contains("1 pod(s) evicted (ns/done)"),
        "{err}"
    );
    // Nothing is sent once the drain has returned.
    let sent = server.requests().len();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(server.requests().len(), sent);
}

#[tokio::test]
async fn a_drain_cancelled_before_it_starts_changes_nothing() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_: &RecordedRequest| Reply::not_found());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = ops::drain(&client, "n1", &drain_opts(), &cancel, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not changed"), "{err}");
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_delete_bound_to_a_uid_spares_an_object_that_took_the_name() {
    let (_, api) = FakeApi::start(Options::default()).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    api.write_kubeconfig(&path).unwrap();
    let kubeconfigs = Kubeconfigs::load(&[path]).unwrap();
    let session = ClusterSession::connect(&kubeconfigs, None).await.unwrap();
    let client = session.client().clone();
    let pods: Api<Pod> = Api::namespaced(client.clone(), "default");
    let uid = pods.get("crashloop").await.unwrap().metadata.uid.unwrap();

    let bound = |uid: &str| DeleteOpts {
        uid: Some(uid.to_owned()),
        ..DeleteOpts::default()
    };
    let delete = |opts| {
        let client = client.clone();
        async move { ops::delete(&client, &Gvr::pods(), Some("default"), "crashloop", opts).await }
    };
    let err = delete(bound("stale")).await.unwrap_err();
    assert!(matches!(err, OpError::Precondition(_)), "{err:?}");
    assert_eq!(
        err.to_string(),
        "pods default/crashloop changed since you selected it; nothing was deleted"
    );
    let err = ops::kill(&client, "default", "crashloop", Some("stale"))
        .await
        .unwrap_err();
    assert!(matches!(err, OpError::Precondition(_)), "{err:?}");
    assert!(pods.get_opt("crashloop").await.unwrap().is_some());

    delete(bound(&uid)).await.unwrap();
    assert!(pods.get_opt("crashloop").await.unwrap().is_none());
    // Gone is still "not found", and without a UID the name is enough.
    let err = delete(bound(&uid)).await.unwrap_err();
    assert!(matches!(err, OpError::NotFound(_)), "{err:?}");
    ops::delete(
        &client,
        &Gvr::pods(),
        Some("default"),
        "db-0",
        DeleteOpts::default(),
    )
    .await
    .unwrap();
    assert!(pods.get_opt("db-0").await.unwrap().is_none());
}

#[tokio::test]
async fn drain_leaves_a_pod_that_took_the_name_of_one_it_listed() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |req: &RecordedRequest| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/v1/pods") => Reply::list(vec![pod("app", json!({}))], "1"),
            ("PATCH", "/api/v1/nodes/n1") => {
                Reply::ok(json!({"apiVersion":"v1","kind":"Node","metadata":{"name":"n1"}}))
            }
            ("POST", "/api/v1/namespaces/ns/pods/app/eviction") => {
                Reply::status(409, "Conflict", "Precondition failed: UID in precondition")
            }
            ("GET", "/api/v1/namespaces/ns/pods/app") => Reply::ok(pod(
                "app",
                json!({"metadata":{"name":"app","namespace":"ns","uid":"uid-new"}}),
            )),
            _ => Reply::not_found(),
        }
    });
    ops::drain(&client, "n1", &drain_opts(), &never(), None)
        .await
        .unwrap();
    let evictions: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.path.ends_with("/eviction"))
        .collect();
    assert_eq!(evictions.len(), 1);
    assert_eq!(
        evictions[0].json_body().unwrap()["deleteOptions"]["preconditions"]["uid"],
        "uid-app"
    );
}

// ------------------------------------------------------------------ gitops

fn application(rv: &str, extra: Value) -> Value {
    let mut app = json!({"apiVersion":"argoproj.io/v1alpha1","kind":"Application",
        "metadata":{"name":"web","namespace":"argocd","resourceVersion":rv},
        "spec":{"syncPolicy":{"syncOptions":["CreateNamespace=true"]}}});
    app.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    app
}

fn applications() -> Gvr {
    Gvr::new("argoproj.io", "v1alpha1", "applications")
}

/// A `409` answer to each of the first `conflicts` patches; the object read
/// back is at version 43.
fn conflicting(conflicts: usize, fresh: Value) -> impl FnMut(&RecordedRequest) -> Reply {
    let mut left = conflicts;
    move |req| match req.method {
        Method::PATCH if left > 0 => {
            left -= 1;
            Reply::status(409, "Conflict", "the object has been modified")
        }
        Method::GET => Reply::ok(fresh.clone()),
        _ => Reply::ok(application("44", json!({}))),
    }
}

#[tokio::test]
async fn flux_reconcile_is_one_annotation_patch() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, |_| Reply::ok(obj("Kustomization", json!({}))));
    let ks = Gvr::new("kustomize.toolkit.fluxcd.io", "v1", "kustomizations");
    let out = ops::flux_reconcile(&client, &ks, Some("flux-system"), "apps", true)
        .await
        .unwrap();
    assert_eq!(out.message, "force reconcile requested: flux-system/apps");
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].path,
        "/apis/kustomize.toolkit.fluxcd.io/v1/namespaces/flux-system/kustomizations/apps"
    );
    assert_eq!(
        reqs[0].content_type.as_deref(),
        Some("application/merge-patch+json")
    );
    let a = &reqs[0].json_body().unwrap()["metadata"]["annotations"];
    let at = a["reconcile.fluxcd.io/requestedAt"].as_str().unwrap();
    assert!(at.parse::<jiff::Timestamp>().is_ok(), "RFC 3339: {at}");
    assert_eq!(a["reconcile.fluxcd.io/forceAt"], at);
}

#[tokio::test]
async fn a_sync_that_conflicts_reads_the_application_again_once() {
    let (client, handle) = mock_client();
    let server = FakeServer::spawn(handle, conflicting(1, application("43", json!({}))));
    let seen = application("42", json!({}));
    let out = ops::argocd_sync(
        &client,
        &applications(),
        Some("argocd"),
        "web",
        &seen,
        false,
    )
    .await
    .unwrap();
    assert_eq!(out.message, "sync requested: argocd/web");
    let reqs = server.requests();
    let methods: Vec<_> = reqs.iter().map(|r| r.method.clone()).collect();
    assert_eq!(methods, [Method::PATCH, Method::GET, Method::PATCH]);
    let first = reqs[0].json_body().unwrap();
    let second = reqs[2].json_body().unwrap();
    assert_eq!(first["metadata"]["resourceVersion"], "42");
    assert_eq!(second["metadata"]["resourceVersion"], "43");
    assert_eq!(
        second["operation"]["sync"]["syncOptions"],
        json!(["CreateNamespace=true"])
    );
}

#[tokio::test]
async fn a_second_conflict_or_a_sync_begun_meanwhile_is_reported() {
    let (client, handle) = mock_client();
    let _server = FakeServer::spawn(handle, conflicting(2, application("43", json!({}))));
    let seen = application("42", json!({}));
    let err = ops::argocd_sync(
        &client,
        &applications(),
        Some("argocd"),
        "web",
        &seen,
        false,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, OpError::Stale(_)), "{err}");

    // Someone else's sync started between the two reads: no second patch.
    let (client, handle) = mock_client();
    let busy = application("43", json!({"operation": {"sync": {}}}));
    let server = FakeServer::spawn(handle, conflicting(1, busy));
    let err = ops::argocd_sync(&client, &applications(), Some("argocd"), "web", &seen, true)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "an operation is already in progress");
    assert_eq!(server.requests().len(), 2);
}
