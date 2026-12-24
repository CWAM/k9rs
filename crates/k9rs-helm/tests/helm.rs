//! Integration tests: fixtures are encoded in-test exactly as Helm/Kubernetes do.

use std::io::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use flate2::Compression;
use flate2::write::GzEncoder;
use k9rs_core::{CellValue, Health, Timestamp};
use k9rs_helm::content::{coalesce, values_yaml};
use k9rs_helm::decode::decode_count;
use k9rs_helm::{
    DecodeCache, Driver, HelmAction, ReleaseId, ReleaseIndex, ReleaseMeta, Status, decode_release,
    diff, helm_cli_argv, hooks, manifest, notes, rows, values,
};
use serde_json::{Value, json};

fn release_json(name: &str, rev: i64, status: &str, chart_ver: &str) -> Value {
    json!({
        "name": name, "namespace": "prod", "version": rev,
        "info": {
            "first_deployed": "2024-01-02T03:04:05.123456789Z",
            "last_deployed": "2024-02-03T04:05:06Z",
            "deleted": "0001-01-01T00:00:00Z",
            "description": format!("rev {rev} done"),
            "status": status, "notes": "Visit http://example",
        },
        "chart": {
            "metadata": {"name": "nginx", "version": chart_ver, "appVersion": "1.25"},
            "values": {"replicas": 1, "image": {"tag": "latest", "pull": "Always"}, "debug": true},
        },
        "config": {"replicas": 3, "image": {"tag": "v2"}, "debug": null},
        "manifest": format!("kind: Deployment\nmetadata:\n  name: {name}\nspec:\n  replicas: {rev}\n"),
        "hooks": [{"name": "h", "kind": "Job", "path": "t/job.yaml",
                   "manifest": "kind: Job\n", "events": ["pre-install"], "weight": 0}],
    })
}

fn gzip_b64(v: &Value) -> String {
    let mut e = GzEncoder::new(Vec::new(), Compression::default());
    e.write_all(v.to_string().as_bytes()).unwrap();
    B64.encode(e.finish().unwrap())
}

fn secret(name: &str, rev: i64, status: &str, rv: &str) -> Value {
    let rel = release_json(name, rev, status, "1.0.0");
    json!({
        "kind": "Secret",
        "metadata": {
            "name": format!("sh.helm.release.v1.{name}.v{rev}"), "namespace": "prod",
            "resourceVersion": rv,
            "labels": {"name": name, "owner": "helm", "status": status,
                       "version": rev.to_string(), "modifiedAt": "1700000000"},
        },
        // k8s base64 of helm base64 of gzip
        "data": {"release": B64.encode(gzip_b64(&rel))},
    })
}

fn meta_only(name: &str, rev: i64, status: &str) -> Value {
    let mut s = secret(name, rev, status, "1");
    s.as_object_mut().unwrap().remove("data");
    s
}

#[test]
fn decode_secret_double_base64() {
    let r = decode_release(&secret("web", 2, "deployed", "9")).unwrap();
    assert_eq!(r.name, "web");
    assert_eq!(r.version, 2);
    assert_eq!(r.info.status, Status::Deployed);
    assert_eq!(r.chart.metadata.label(), "nginx-1.0.0");
    assert_eq!(r.chart.metadata.app_version, "1.25");
    assert!(r.info.first_deployed.is_some());
    assert!(r.info.last_deployed.is_some());
    assert_eq!(r.hooks.len(), 1);
}

#[test]
fn decode_configmap_single_base64() {
    let cm = json!({
        "kind": "ConfigMap",
        "metadata": {"name": "sh.helm.release.v1.web.v1", "namespace": "prod",
                     "labels": {"owner": "helm", "name": "web", "status": "deployed", "version": "1"}},
        "data": {"release": gzip_b64(&release_json("web", 1, "deployed", "1.0.0"))},
    });
    assert_eq!(decode_release(&cm).unwrap().version, 1);
    assert_eq!(
        ReleaseMeta::from_object(&cm).unwrap().driver,
        Driver::ConfigMap
    );
}

#[test]
fn decode_prebuilt_fixture_string() {
    // gzip+base64 of {"name":"x","version":7,"info":{"status":"failed"}} produced by Go's helm.
    let mut e = GzEncoder::new(Vec::new(), Compression::fast());
    e.write_all(br#"{"name":"x","version":7,"info":{"status":"failed"}}"#)
        .unwrap();
    let helm_b64 = B64.encode(e.finish().unwrap());
    assert!(helm_b64.starts_with("H4sI"), "gzip magic as base64");
    let obj = json!({"data": {"release": B64.encode(&helm_b64)}, "metadata": {"namespace": "ns"}});
    let r = decode_release(&obj).unwrap();
    assert_eq!((r.version, r.info.status), (7, Status::Failed));
    assert_eq!(r.namespace, "ns");
}

#[test]
fn decode_uncompressed_json_accepted() {
    let obj = json!({"data": {"release": B64.encode(r#"{"name":"p","version":1}"#)}});
    assert_eq!(decode_release(&obj).unwrap().name, "p");
}

#[test]
fn corrupt_payloads_error_not_panic() {
    let cases = [
        json!({"metadata": {}}),
        json!({"data": {"release": "!!!not base64!!!"}}),
        json!({"data": {"release": B64.encode(B64.encode(b"hello"))}}),
        json!({"data": {"release": B64.encode(B64.encode([0x1f, 0x8b, 1, 2, 3]))}}),
        json!({"data": {"release": B64.encode("{not json")}}),
        json!({"data": {"release": ""}}),
    ];
    for c in cases {
        assert!(decode_release(&c).is_err(), "{c}");
    }
}

#[test]
fn index_includes_failed_and_pending() {
    let objs = vec![
        meta_only("web", 1, "superseded"),
        meta_only("web", 2, "failed"),
        meta_only("db", 1, "pending-install"),
        meta_only("old", 3, "uninstalled"),
        json!({"kind": "Secret", "metadata": {"name": "other", "namespace": "prod"}}),
    ];
    let idx = ReleaseIndex::build(&objs);
    assert_eq!(idx.len(), 3);
    let web = ReleaseId {
        namespace: "prod".into(),
        name: "web".into(),
    };
    assert_eq!(idx.latest_of(&web).unwrap().status, Status::Failed);
    let revs: Vec<_> = idx.history(&web).iter().map(|m| m.revision).collect();
    assert_eq!(revs, [1, 2]);
    let st: Vec<_> = idx.latest().map(|m| m.status).collect();
    assert_eq!(
        st,
        [Status::PendingInstall, Status::Uninstalled, Status::Failed]
    );
}

#[test]
fn index_apply_and_remove() {
    let mut idx = ReleaseIndex::new();
    idx.apply(&meta_only("web", 1, "deployed"));
    idx.apply(&meta_only("web", 2, "deployed"));
    idx.remove(&meta_only("web", 2, "deployed"));
    let id = ReleaseId {
        namespace: "prod".into(),
        name: "web".into(),
    };
    assert_eq!(idx.latest_of(&id).unwrap().revision, 1);
    idx.remove(&meta_only("web", 1, "deployed"));
    assert!(idx.is_empty());
}

#[test]
fn index_name_with_dots() {
    let o = json!({"metadata": {"name": "sh.helm.release.v1.my.app.v12", "namespace": "n"}});
    let m = ReleaseMeta::from_object(&o).unwrap();
    assert_eq!((m.id.name.as_str(), m.revision), ("my.app", 12));
}

#[test]
fn big_index_does_not_decode() {
    let before = decode_count();
    let mut objs = Vec::new();
    for r in 0..1000 {
        for v in 1..=10 {
            let status = if v == 10 { "deployed" } else { "superseded" };
            let mut o = meta_only(&format!("rel{r}"), v, status);
            o["data"] = json!({"release": "garbage-that-would-fail-to-decode"});
            objs.push(o);
        }
    }
    let idx = ReleaseIndex::build(&objs);
    assert_eq!(idx.len(), 1000);
    assert_eq!(idx.latest().count(), 1000);
    assert_eq!(
        decode_count(),
        before,
        "index build must not decode payloads"
    );
}

#[test]
fn cache_memoises_by_resource_version() {
    let before = decode_count();
    let mut cache = DecodeCache::new(2);
    let o1 = secret("web", 1, "deployed", "10");
    let m1 = ReleaseMeta::from_object(&o1).unwrap();
    cache.get_or_decode(&m1, &o1).unwrap();
    cache.get_or_decode(&m1, &o1).unwrap();
    assert_eq!(decode_count() - before, 1);
    // New resourceVersion → new decode.
    let o1b = secret("web", 1, "deployed", "11");
    let m1b = ReleaseMeta::from_object(&o1b).unwrap();
    cache.get_or_decode(&m1b, &o1b).unwrap();
    assert_eq!(decode_count() - before, 2);
    // Capacity 2: a third entry evicts the oldest.
    let o2 = secret("web", 2, "deployed", "12");
    let m2 = ReleaseMeta::from_object(&o2).unwrap();
    cache.get_or_decode(&m2, &o2).unwrap();
    assert_eq!(cache.len(), 2);
    assert!(cache.get(&m1).is_none());
    // Errors aren't cached.
    let bad = json!({"metadata": {"name": "sh.helm.release.v1.z.v1", "namespace": "n"}, "data": {"release": "!"}});
    let mb = ReleaseMeta::from_object(&bad).unwrap();
    assert!(cache.get_or_decode(&mb, &bad).is_err());
    assert!(cache.get(&mb).is_none());
}

#[test]
fn coalesce_cases() {
    let d = json!({"a": 1, "m": {"x": 1, "y": 2}, "l": [1, 2], "del": 1});
    let u = json!({"m": {"y": 9, "z": 3}, "l": [3], "del": null, "new": "n"});
    let out = coalesce(d.as_object().unwrap(), u.as_object().unwrap());
    assert_eq!(
        Value::Object(out),
        json!({"a": 1, "m": {"x": 1, "y": 9, "z": 3}, "l": [3], "new": "n"})
    );
    // Scalar replaced by map and vice versa.
    let out = coalesce(
        json!({"k": 1, "j": {"a": 1}}).as_object().unwrap(),
        json!({"k": {"a": 1}, "j": 5}).as_object().unwrap(),
    );
    assert_eq!(Value::Object(out), json!({"k": {"a": 1}, "j": 5}));
    // Empty inputs.
    assert!(coalesce(&serde_json::Map::new(), &serde_json::Map::new()).is_empty());
}

#[test]
fn values_user_vs_computed() {
    let r = decode_release(&secret("web", 1, "deployed", "1")).unwrap();
    assert_eq!(
        Value::Object(values(&r, false)),
        json!({"replicas": 3, "image": {"tag": "v2"}, "debug": null})
    );
    assert_eq!(
        Value::Object(values(&r, true)),
        json!({"replicas": 3, "image": {"tag": "v2", "pull": "Always"}})
    );
    insta::assert_snapshot!("values_all", values_yaml(&r, true));
    assert_eq!(notes(&r), "Visit http://example");
    assert!(manifest(&r).contains("kind: Deployment"));
    insta::assert_snapshot!("hooks", hooks(&r));
}

#[test]
fn diff_snapshot() {
    let a = decode_release(&secret("web", 1, "superseded", "1")).unwrap();
    let mut b = decode_release(&secret("web", 2, "deployed", "2")).unwrap();
    b.config.insert("replicas".into(), json!(5));
    insta::assert_snapshot!("diff", diff(&a, &b));
    assert_eq!(diff(&a, &a), "");
}

fn dump(rows: &[k9rs_core::Row], now: Timestamp) -> String {
    rows.iter()
        .map(|r| {
            let cells: Vec<_> = r.cells.iter().map(|c| c.display(now)).collect();
            format!("{:?} | {}", r.health, cells.join(" | "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn row_snapshots() {
    let now: Timestamp = "2024-02-04T04:05:06Z".parse().unwrap();
    let objs = vec![
        secret("web", 1, "superseded", "1"),
        secret("web", 2, "failed", "2"),
        secret("db", 1, "pending-install", "3"),
        secret("ok", 4, "deployed", "4"),
        secret("gone", 1, "uninstalled", "5"),
    ];
    let idx = ReleaseIndex::build(&objs);
    let by_name = |m: &ReleaseMeta| {
        objs.iter()
            .find(|o| o["metadata"]["name"] == m.object_name.as_str())
            .unwrap()
            .clone()
    };

    let mut cache = DecodeCache::new(16);
    let list: Vec<_> = idx
        .latest()
        .map(|m| {
            let rel = cache.get_or_decode(m, &by_name(m)).ok();
            rows::release_row(m, rel.as_deref())
        })
        .collect();
    insta::assert_snapshot!("list_rows", dump(&list, now));
    assert_eq!(list.iter().filter(|r| r.health == Health::Error).count(), 1);

    // Not yet decoded → label-only fallback.
    let m = idx.latest().next().unwrap();
    let r = rows::release_row(m, None);
    assert_eq!(r.cells[4], CellValue::Text("-".into()));
    assert_eq!(
        r.cells[7],
        CellValue::Timestamp(Timestamp::from_second(1_700_000_000).unwrap())
    );

    let web = ReleaseId {
        namespace: "prod".into(),
        name: "web".into(),
    };
    let hist: Vec<_> = idx
        .history(&web)
        .into_iter()
        .map(|m| rows::history_row(m, cache.get(m).as_deref()))
        .collect();
    insta::assert_snapshot!("history_rows", dump(&hist, now));
    assert_eq!(hist[1].key.name, "web:2");
    assert_eq!(rows::release_columns().len(), list[0].cells.len());
    assert_eq!(rows::history_columns().len(), hist[0].cells.len());
}

#[test]
fn cli_argv() {
    let v = helm_cli_argv(
        &HelmAction::Rollback { rev: 3 },
        "web",
        "prod",
        Some("ctx"),
        Some("/k/config".as_ref()),
    );
    assert_eq!(
        v,
        [
            "helm",
            "rollback",
            "web",
            "3",
            "--namespace",
            "prod",
            "--kube-context",
            "ctx",
            "--kubeconfig",
            "/k/config"
        ]
    );
    assert_eq!(
        helm_cli_argv(&HelmAction::Uninstall, "web", "p", None, None),
        ["helm", "uninstall", "web", "--namespace", "p"]
    );
}

#[test]
fn coalesce_merges_subchart_and_global_tables_like_helm() {
    // What helm stores for a chart with a `redis` subchart: the subchart's
    // defaults and `global` sit in the parent's values.
    let defaults = json!({"global": {"registry": "docker.io", "pull": "Always"},
                          "redis": {"global": {}, "port": 6379, "auth": {"enabled": true}}});
    let user = json!({"global": {"registry": "example.org"},
                      "redis": {"auth": {"enabled": false, "extra": null}}, "unset": null});
    let out = coalesce(defaults.as_object().unwrap(), user.as_object().unwrap());
    assert_eq!(
        Value::Object(out),
        json!({"global": {"registry": "example.org", "pull": "Always"},
               "redis": {"global": {}, "port": 6379, "auth": {"enabled": false, "extra": null}},
               "unset": null})
    );
}

#[test]
fn metadata_objects_take_the_driver_of_their_watch() {
    // Metadata watches do not say whether they list secrets or config maps.
    let mut obj = meta_only("web", 1, "deployed");
    obj.as_object_mut().unwrap().remove("kind");
    let mut idx = ReleaseIndex::new();
    assert!(idx.apply_as(&obj, Driver::ConfigMap));
    let driver = |i: &ReleaseIndex| i.latest().map(|m| m.driver).collect::<Vec<_>>();
    assert_eq!(driver(&idx), [Driver::ConfigMap]);
    // The other driver's deletes and relists leave it alone.
    assert!(!idx.remove_as(&obj, Driver::Secret));
    idx.clear(Driver::Secret);
    assert_eq!(idx.len(), 1);
    assert!(idx.remove_as(&obj, Driver::ConfigMap));
    assert!(idx.is_empty());
    idx.apply_as(&obj, Driver::ConfigMap);
    idx.clear(Driver::ConfigMap);
    assert!(idx.is_empty());
}
