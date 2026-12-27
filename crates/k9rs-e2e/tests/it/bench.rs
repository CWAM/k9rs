//! Scale benchmark against a KWOK cluster (skipped unless `K9RS_BENCH_KUBECONFIG` is set).
//!
//! Subscribes to every pod and records time-to-first-snapshot and RSS. When
//! `K9RS_BENCH_OUT` is set, one JSON line is appended to that file.

use std::io::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use k9rs_core::{Gvr, Scope};
use k9rs_e2e::{BENCH_ENV, client_for_env, initial_snapshot, rss_kib};
use k9rs_kube::ClusterSession;
use serde_json::json;

#[tokio::test]
async fn all_pods_first_snapshot() {
    let Some(client) = client_for_env(BENCH_ENV).await else {
        return;
    };
    let rss_before = rss_kib();
    let session = ClusterSession::from_client(client);
    let started = Instant::now();
    let mut sub = session
        .reflectors()
        .subscribe(&Gvr::core("v1", "pods"), &Scope::AllNamespaces);
    let snap = initial_snapshot(&mut sub, Duration::from_mins(10))
        .await
        .expect("first snapshot");
    let elapsed = started.elapsed();
    let rss_after = rss_kib();

    let line = json!({
        "ts": SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        "bench": "all_pods_first_snapshot",
        "pods": snap.objects.len(),
        "expected_pods": std::env::var("K9RS_BENCH_PODS").ok(),
        "nodes": std::env::var("K9RS_BENCH_NODES").ok(),
        "first_snapshot_ms": u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        "rss_kib_before": rss_before,
        "rss_kib_after": rss_after,
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
    });
    println!("BENCH {line}");
    if let Some(out) = std::env::var_os("K9RS_BENCH_OUT") {
        let out = std::path::PathBuf::from(out);
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir).expect("create bench dir");
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&out)
            .expect("open results");
        writeln!(f, "{line}").expect("write results");
    }
}
