#![allow(clippy::format_push_string)]
//! Snapshot tests: render hand-written `kubectl get -o json` fixtures through the
//! built-in descriptors and snapshot the resulting tables.

use std::collections::BTreeMap;

use k9rs_core::{CellValue, ColumnSpec, Gvr, Health, ObjectKey, Quantity, Row, Timestamp};
use k9rs_resources::{
    DataSource, Descriptor, MetricsSample, MetricsSet, Registry, RenderCtx, ServerColumn,
    ServerRow, ServerTable, UserColumns, cell_fn_names, cell_matches_kind,
};
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let p = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap()
}

fn now() -> Timestamp {
    "2026-12-21T12:00:00Z".parse().unwrap()
}

fn items(v: &Value) -> Vec<Value> {
    v.as_array().unwrap().clone()
}

/// Render as a plain-text table (all columns incl. wide) plus a HEALTH column.
fn table(d: &Descriptor, objs: &[Value], rc: &RenderCtx<'_>) -> String {
    let specs = d.column_specs(rc.all_namespaces);
    let rows = d.render_all(objs, rc);
    assert_eq!(rows.len(), objs.len(), "every fixture object renders");
    for r in &rows {
        assert_eq!(r.cells.len(), specs.len());
        for (c, s) in r.cells.iter().zip(&specs) {
            assert!(
                cell_matches_kind(c, s.kind),
                "{}: {c:?} is not {:?}",
                s.name,
                s.kind
            );
        }
    }
    render_text(&specs, &rows)
}

fn render_text(specs: &[ColumnSpec], rows: &[Row]) -> String {
    let mut out = String::new();
    for r in rows {
        out.push_str(&format!("--- {} [{:?}]\n", r.key, r.health));
        for (s, c) in specs.iter().zip(&r.cells) {
            let w = if s.wide { "*" } else { " " };
            out.push_str(&format!("{w}{:<22} {}\n", s.name, c.display(now())));
        }
    }
    out
}

fn reg() -> Registry {
    Registry::builtin()
}

fn render_kind(gvr: &Gvr, objs: &[Value], all_ns: bool) -> String {
    let reg = reg();
    let d = reg
        .get(gvr)
        .unwrap_or_else(|| panic!("descriptor for {gvr}"));
    table(
        d,
        objs,
        &RenderCtx {
            all_namespaces: all_ns,
            metrics: None,
        },
    )
}

fn health_of(gvr: &Gvr, obj: &Value) -> Health {
    reg()
        .get(gvr)
        .unwrap()
        .render(obj, &RenderCtx::default())
        .unwrap()
        .health
}

fn status_of(obj: &Value) -> String {
    let reg = reg();
    let d = reg.get(&Gvr::pods()).unwrap();
    let specs = d.column_specs(false);
    let row = d.render(obj, &RenderCtx::default()).unwrap();
    let i = specs.iter().position(|s| s.name == "STATUS").unwrap();
    row.cells[i].display(now())
}

#[test]
fn pods_snapshot() {
    insta::assert_snapshot!(render_kind(&Gvr::pods(), &items(&fixture("pods")), true));
}

#[test]
fn pod_statuses() {
    let pods = items(&fixture("pods"));
    let got: Vec<(String, String)> = pods
        .iter()
        .map(|p| {
            (
                p["metadata"]["name"].as_str().unwrap().to_owned(),
                status_of(p),
            )
        })
        .collect();
    let want = [
        ("web-running", "Running"),
        ("web-pending", "Pending"),
        ("web-creating", "ContainerCreating"),
        ("api-crashloop", "CrashLoopBackOff"),
        ("web-terminating", "Terminating"),
        ("migrate-completed", "Completed"),
        ("db-init", "Init:1/2"),
        ("db-initfail", "Init:Error"),
        ("lost", "Unknown"),
        ("with-sidecar", "Running"),
    ];
    for ((n, s), (wn, ws)) in got.iter().zip(want) {
        assert_eq!((n.as_str(), s.as_str()), (wn, ws));
    }
}

#[test]
fn pod_health() {
    let pods = items(&fixture("pods"));
    let h: Vec<Health> = pods.iter().map(|p| health_of(&Gvr::pods(), p)).collect();
    assert_eq!(
        h,
        [
            Health::Ok,        // running
            Health::Warn,      // pending
            Health::Warn,      // creating
            Health::Error,     // crashloop
            Health::Warn,      // terminating
            Health::Completed, // completed
            Health::Error,     // Init:1/2 (k9s flags unready init pods)
            Health::Error,     // Init:Error
            Health::Error,     // Unknown / lost
            Health::Ok,        // sidecar
        ]
    );
}

#[test]
fn pods_with_metrics() {
    let pods = items(&fixture("pods"));
    let mut m = MetricsSet::new();
    let key = |n: &str| ObjectKey::new(Gvr::pods(), Some("default".into()), n);
    let s = |cpu, mem_mi: i128| MetricsSample {
        cpu: Quantity::from_milli(cpu),
        memory: Quantity::from_units(mem_mi * 1024 * 1024),
    };
    m.insert_pod_containers(
        key("web-running"),
        [("web".into(), s(50, 64)), ("sidecar".into(), s(25, 32))],
    );
    m.insert_pod_containers(key("api-crashloop"), [("api".into(), s(300, 600))]);
    let reg = reg();
    let d = reg.get(&Gvr::pods()).unwrap();
    let out = table(
        d,
        &pods[..4],
        &RenderCtx {
            all_namespaces: false,
            metrics: Some(&m),
        },
    );
    insta::assert_snapshot!(out);
}

#[test]
fn containers_subview() {
    let pods = items(&fixture("pods"));
    let objs = Registry::container_objects(&pods[0]);
    assert_eq!(objs.len(), 2);
    let mut m = MetricsSet::new();
    m.insert_pod_containers(
        ObjectKey::new(Gvr::pods(), Some("default".into()), "web-running"),
        [(
            "web".into(),
            MetricsSample {
                cpu: Quantity::from_milli(150),
                memory: Quantity::from_units(200 * 1024 * 1024),
            },
        )],
    );
    let reg = reg();
    let d = reg.get(&Registry::containers_gvr()).unwrap();
    insta::assert_snapshot!(table(
        d,
        &objs,
        &RenderCtx {
            all_namespaces: false,
            metrics: Some(&m)
        }
    ));
    // init containers are listed first with an I prefix
    let objs = Registry::container_objects(&pods[9]);
    assert_eq!(objs[0]["idx"], "I1");
    assert_eq!(objs[1]["idx"], "1");
}

#[test]
fn nodes_snapshot() {
    let nodes = items(&fixture("nodes"));
    let reg = reg();
    let d = reg.get(&Gvr::nodes()).unwrap();
    let mut m = MetricsSet::new();
    let k = ObjectKey::new(Gvr::nodes(), None, "node-1");
    m.insert_object(
        k,
        MetricsSample {
            cpu: Quantity::from_milli(1000),
            memory: Quantity::from_units(4 * 1024 * 1024 * 1024),
        },
    );
    m.set_node_pod_count("node-1", 17);
    insta::assert_snapshot!(table(
        d,
        &nodes,
        &RenderCtx {
            all_namespaces: true,
            metrics: Some(&m)
        }
    ));
    let h: Vec<_> = nodes.iter().map(|n| health_of(&Gvr::nodes(), n)).collect();
    assert_eq!(h, [Health::Ok, Health::Error, Health::Warn]);
}

#[test]
fn deployments_snapshot() {
    let deps = items(&fixture("deployments"));
    insta::assert_snapshot!(render_kind(&Gvr::deployments(), &deps, true));
    let h: Vec<_> = deps
        .iter()
        .map(|d| health_of(&Gvr::deployments(), d))
        .collect();
    assert_eq!(h, [Health::Ok, Health::Error, Health::Ok]);
}

#[test]
fn jobs_snapshot() {
    let jobs = items(&fixture("jobs"));
    insta::assert_snapshot!(render_kind(&Gvr::jobs(), &jobs, false));
    let h: Vec<_> = jobs.iter().map(|d| health_of(&Gvr::jobs(), d)).collect();
    assert_eq!(h, [Health::Completed, Health::Error, Health::Ok]);
}

#[test]
fn events_snapshot() {
    let ev = items(&fixture("events"));
    insta::assert_snapshot!(render_kind(&Gvr::events(), &ev, true));
    assert_eq!(health_of(&Gvr::events(), &ev[0]), Health::Ok);
    assert_eq!(health_of(&Gvr::events(), &ev[1]), Health::Error);
}

#[test]
fn every_other_kind_snapshot() {
    let misc = fixture("misc");
    let reg = reg();
    let mut out = String::new();
    let map: BTreeMap<String, Value> = serde_json::from_value(misc).unwrap();
    for (gvr, objs) in &map {
        let g: Gvr = gvr.parse().unwrap();
        let d = reg.get(&g).unwrap_or_else(|| panic!("no descriptor {g}"));
        out.push_str(&format!("===== {g}\n"));
        out.push_str(&table(d, &items(objs), &RenderCtx::default()));
    }
    insta::assert_snapshot!(out);
}

/// Cluster-scoped and control-plane kinds added in wave 7 (see `builtin.yaml`).
#[test]
fn cluster_kinds_snapshot() {
    let reg = reg();
    let map: BTreeMap<String, Value> = serde_json::from_value(fixture("cluster_kinds")).unwrap();
    let mut out = String::new();
    for (gvr, objs) in &map {
        let g: Gvr = gvr.parse().unwrap();
        let d = reg.get(&g).unwrap_or_else(|| panic!("no descriptor {g}"));
        out.push_str(&format!("===== {g}\n"));
        out.push_str(&table(d, &items(objs), &RenderCtx::default()));
    }
    insta::assert_snapshot!(out);
}

/// Health colouring of the kinds that have a health function.
#[test]
fn cluster_kinds_health() {
    let map: BTreeMap<String, Value> = serde_json::from_value(fixture("cluster_kinds")).unwrap();
    let h = |gvr: &str| -> Vec<Health> {
        let g: Gvr = gvr.parse().unwrap();
        map[gvr]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| health_of(&g, o))
            .collect()
    };
    assert_eq!(
        h("certificates.k8s.io/v1/certificatesigningrequests"),
        [Health::Warn, Health::Ok, Health::Error]
    );
    assert_eq!(
        h("storage.k8s.io/v1/volumeattachments"),
        [Health::Ok, Health::Error]
    );
    assert_eq!(
        h("apiregistration.k8s.io/v1/apiservices"),
        [Health::Ok, Health::Error, Health::Ok]
    );
    assert_eq!(
        h("flowcontrol.apiserver.k8s.io/v1/flowschemas"),
        [Health::Ok, Health::Warn]
    );
}

#[test]
fn builtin_descriptors_are_valid_and_cover_required_kinds() {
    let reg = Registry::try_builtin().expect("valid");
    let names = cell_fn_names();
    assert!(names.contains(&"pod_status"));
    for g in Gvr::well_known() {
        if g.resource == "contexts" {
            continue;
        }
        assert!(reg.get(&g).is_some(), "missing descriptor for {g}");
    }
    for d in reg.iter() {
        assert!(d.is_prepared());
        assert!(
            d.columns
                .iter()
                .any(|c| c.name == "NAME" || c.name == "IDX"),
            "{}",
            d.gvr
        );
        if d.namespaced && *d.gvr != Registry::containers_gvr() {
            assert!(
                d.columns.iter().any(|c| c.when.is_some()),
                "{} lacks NAMESPACE",
                d.gvr
            );
        }
    }
    assert!(reg.len() >= 25);
}

#[test]
fn invalid_descriptors_are_rejected() {
    let bad_fn = "- gvr: v1/pods\n  columns: [{ name: X, fn: nope }]\n";
    assert!(
        Descriptor::from_yaml(bad_fn)
            .unwrap_err()
            .to_string()
            .contains("unknown function")
    );
    let bad_health = "- gvr: v1/pods\n  health: nope\n  columns: [{ name: X, path: .a }]\n";
    assert!(Descriptor::from_yaml(bad_health).is_err());
    let two = "- gvr: v1/pods\n  columns: [{ name: X, path: .a, fn: age }]\n";
    assert!(Descriptor::from_yaml(two).is_err());
    let bad_path = "- gvr: v1/pods\n  columns: [{ name: X, path: '.a[' }]\n";
    assert!(Descriptor::from_yaml(bad_path).is_err());
    let unknown_key = "- gvr: v1/pods\n  colums: []\n";
    assert!(Descriptor::from_yaml(unknown_key).is_err());
}

#[test]
fn user_views_merge() {
    let mut reg = reg();
    let warnings = reg.merge_user_views(&[
        UserColumns {
            gvr: Gvr::pods(),
            columns: vec![
                "NAMESPACE".into(),
                "NAME".into(),
                "Zone:.metadata.labels['topology.kubernetes.io/zone']".into(),
                "Image:.spec.containers[*].image|W".into(),
                "STATUS".into(),
                "QOS|S".into(),
                "NOPE".into(),
                "Created:.metadata.creationTimestamp|T".into(),
            ],
        },
        UserColumns {
            gvr: Gvr::new("x.io", "v1", "foos"),
            columns: vec!["NAME".into()],
        },
    ]);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    let d = reg.get(&Gvr::pods()).unwrap();
    let names: Vec<String> = d
        .column_specs(true)
        .iter()
        .map(|c| c.name.clone())
        .collect();
    assert_eq!(
        names,
        [
            "NAMESPACE",
            "NAME",
            "Zone",
            "Image",
            "STATUS",
            "QOS",
            "Created"
        ]
    );
    let pods = items(&fixture("pods"));
    let mut p = pods[0].clone();
    p["metadata"]["labels"]["topology.kubernetes.io/zone"] = "eu-1a".into();
    let row = d
        .render(
            &p,
            &RenderCtx {
                all_namespaces: true,
                metrics: None,
            },
        )
        .unwrap();
    assert_eq!(row.cells[2], CellValue::Text("eu-1a".into()));
    assert_eq!(
        row.cells[3],
        CellValue::Text("img/web:1,img/sidecar:1".into())
    );
    assert!(matches!(row.cells[6], CellValue::Timestamp(_)));
    // Row colouring keeps working even though VALID is not listed.
    assert_eq!(row.health, Health::Ok);
}

#[test]
fn server_table_fallback() {
    let t: ServerTable = serde_json::from_str(
        r#"{
        "kind":"Table","apiVersion":"meta.k8s.io/v1",
        "columnDefinitions":[
          {"name":"Name","type":"string","format":"name"},
          {"name":"Replicas","type":"integer"},
          {"name":"Age","type":"string"},
          {"name":"Selector","type":"string","priority":1}],
        "rows":[
          {"cells":["foo",3,"5d","app=foo"],"object":{"kind":"PartialObjectMetadata","metadata":{"name":"foo","namespace":"ns","labels":{"a":"b"}}}},
          {"cells":["bar",12,"1d","app=bar"],"object":{"metadata":{"name":"bar","namespace":"ns"}}}]}"#,
    )
    .unwrap();
    let gvr = Gvr::new("example.com", "v1", "foos");
    let d = Descriptor::from_table_columns(gvr, true, &t.column_definitions);
    let specs = d.column_specs(true);
    assert_eq!(
        specs
            .iter()
            .map(|s| (s.name.as_str(), s.wide))
            .collect::<Vec<_>>(),
        [
            ("NAMESPACE", false),
            ("NAME", false),
            ("REPLICAS", false),
            ("AGE", false),
            ("SELECTOR", true)
        ]
    );
    let rows: Vec<Row> = t
        .rows
        .iter()
        .filter_map(|r| {
            d.render_table_row(
                r,
                &RenderCtx {
                    all_namespaces: true,
                    metrics: None,
                },
            )
        })
        .collect();
    assert_eq!(rows[0].cells[2], CellValue::Int(3));
    assert_eq!(rows[1].cells[2], CellValue::Int(12));
    assert_eq!(rows[0].cells[0], CellValue::Text("ns".into()));
    assert_eq!(rows[0].labels["a"], "b");
    assert_eq!(rows[0].key.to_string(), "ns/foo");
}

/// 50k pods. Run `cargo test -p k9rs-resources --release -- --ignored perf` to see timing;
/// no timing assertions (debug builds are 20-50× slower).
#[test]
#[ignore = "perf smoke; run in release"]
fn perf_render_50k_pods() {
    let pods = items(&fixture("pods"));
    let reg = reg();
    let d = reg.get(&Gvr::pods()).unwrap();
    let objs: Vec<Value> = (0..50_000)
        .map(|i| {
            let mut p = pods[i % pods.len()].clone();
            p["metadata"]["name"] = format!("pod-{i}").into();
            p
        })
        .collect();
    let start = std::time::Instant::now();
    let rows = d.render_all(
        &objs,
        &RenderCtx {
            all_namespaces: true,
            metrics: None,
        },
    );
    eprintln!("rendered {} pods in {:?}", rows.len(), start.elapsed());
    assert_eq!(rows.len(), 50_000);
}

#[test]
fn secrets_are_listed_without_downloading_their_bodies() {
    let registry = Registry::builtin();
    let of = |resource: &str| registry.get(&Gvr::core("v1", resource)).expect(resource);
    assert_eq!(of("pods").source(), DataSource::Full);
    assert_eq!(of("secrets").source(), DataSource::ServerTable);
    assert_eq!(of("configmaps").source(), DataSource::ServerTable);
    let roles = Gvr::new("rbac.authorization.k8s.io", "v1", "roles");
    assert_eq!(
        registry.get(&roles).expect("roles").source(),
        DataSource::Metadata
    );

    let column = |name: &str, kind: &str| ServerColumn {
        name: name.to_owned(),
        kind: kind.to_owned(),
        ..ServerColumn::default()
    };
    let desc = of("secrets").with_server_cells(&[
        column("Name", "string"),
        column("Type", "string"),
        column("Data", "integer"),
    ]);
    let row = ServerRow {
        cells: vec![json!("tls"), json!("kubernetes.io/tls"), json!(2)],
        object: json!({"metadata": {"name": "tls", "namespace": "n"}}),
    };
    let rc = RenderCtx {
        all_namespaces: false,
        metrics: None,
    };
    let row = desc.render_table_row(&row, &rc).expect("named");
    assert_eq!(row.cells[0], CellValue::Text("tls".into()));
    assert_eq!(row.cells[1], CellValue::Text("kubernetes.io/tls".into()));
    assert_eq!(row.cells[2], CellValue::Int(2));
}

/// GPU and ephemeral-storage columns on pods and nodes.
#[test]
fn gpu_and_ephemeral_storage_columns() {
    let pod = serde_json::json!({
        "metadata": {"name": "train"},
        "spec": {"containers": [{"name": "c", "resources": {
            "requests": {"ephemeral-storage": "1Gi", "nvidia.com/gpu": "1"},
            "limits": {"ephemeral-storage": "2Gi", "nvidia.com/gpu": "2"},
        }}]},
    });
    let node = serde_json::json!({
        "metadata": {"name": "n1"},
        "status": {"allocatable": {"ephemeral-storage": "10Gi", "nvidia.com/gpu": "4"}},
    });
    let text = render_kind(&Gvr::new("", "v1", "pods"), &[pod], false);
    assert!(text.contains("1:2") && text.contains("1024:2048"), "{text}");
    let text = render_kind(&Gvr::new("", "v1", "nodes"), &[node], false);
    assert!(text.contains("EPH/A") && text.contains("10240"), "{text}");
}
