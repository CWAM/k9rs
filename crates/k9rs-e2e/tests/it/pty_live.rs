//! Live data: the UI follows changes to the fake cluster, large lists, and the
//! views that show metrics.
#![cfg(unix)]

use std::time::Duration;

use crate::util::start;
use k9rs_e2e::pty::{ROWS, Session, WAIT};
use k9rs_fakeapi::Options;
use serde_json::json;

const ESC: &str = "\x1b";

#[test]
fn created_changed_and_deleted_pods_show_without_refresh() {
    let Some(s) = Session::start_ready() else {
        return;
    };
    let pods = s.api.store().find("", "v1", "pods").expect("pods resource");
    s.api
        .store()
        .create(
            &pods,
            Some("default"),
            json!({
                "metadata": {"name": "late-arrival"},
                "spec": {"nodeName": "k9rs-worker", "containers": [{"name": "c", "image": "busybox"}]},
            }),
        )
        .expect("create");
    s.term.expect("late-arrival");
    let restarts = |screen: &str, n: &str| {
        screen
            .lines()
            .any(|l| l.contains("crashloop") && l.split_whitespace().any(|w| w == n))
    };
    s.term
        .wait_until(WAIT, |sc| restarts(sc, "17"))
        .expect("the fixture's restart count");
    s.api
        .store()
        .update(&pods, Some("default"), "crashloop", |p| {
            p["status"]["containerStatuses"][0]["restartCount"] = json!(99);
            Ok(())
        })
        .expect("update");
    s.term
        .wait_until(WAIT, |sc| restarts(sc, "99"))
        .expect("the new restart count");
    s.api
        .store()
        .delete(&pods, Some("default"), "late-arrival")
        .expect("delete");
    s.term.expect_gone("late-arrival");
}

/// A list this large is drawn in two steps (first screen, then everything).
#[test]
fn a_large_list_shows_its_first_screen_and_then_every_row() {
    let opts = Options {
        pods: 6000,
        ..Options::default()
    };
    let Some(mut s) = Session::start(opts, &["-A"]) else {
        return;
    };
    // Wide enough that the pod names are not truncated.
    s.term.resize(ROWS, 220);
    s.term.expect("synthetic-00000");
    // Sorts last among the synthetic pods: not part of the first screen.
    s.term.send("/synthetic-05999");
    let row = |screen: &str| {
        screen
            .lines()
            .any(|l| l.contains("load-9") && l.contains("synthetic-05999"))
    };
    s.term
        .wait_until(Duration::from_mins(1), row)
        .expect("the last pod");
}

#[test]
fn pulses_capacity_and_sparklines_show_live_numbers() {
    let config = "k9rs:\n  metrics_interval_secs: 1\n  sparklines: true\n";
    let Some(mut s) = start(Options::default(), &[("config.yaml", config)], &[]) else {
        return;
    };
    s.term.expect("CPU-TREND");
    s.term.expect("█");

    s.term.send(":pu\r");
    s.term.expect("WARNING EVENTS");
    s.term.expect("ready ");
    let screen = s.term.expect("run ");
    assert!(!screen.contains("ready 0/0"), "{screen}");
    // Third tile: pods, on its running row. Enter opens those, Esc comes back,
    // Esc leaves.
    s.term.send("ll\r");
    s.term.expect("RESTARTS");
    s.term.expect("status.phase=Running");
    s.term.expect_gone("pending-pod");
    s.term.send(ESC);
    s.term.expect("WARNING EVENTS");
    s.term.expect("run ");
    s.term.send(ESC);
    s.term.expect_gone("WARNING EVENTS");

    s.term.send(":cap all\r");
    s.term.expect("Cluster totals");
    s.term
        .wait_until(WAIT, |sc| {
            sc.lines()
                .any(|l| l.contains("k9rs-worker") && l.contains('%'))
        })
        .expect("a node row with percentages");
    s.term.send("\t");
    s.term.expect("kube-system");
    s.term.send(ESC);
    s.term.expect_gone("Cluster totals");

    // Without `all`: the current namespace, until `0` shows all.
    s.term.send(":capacity\r");
    s.term.expect("pods of default only");
    s.term.send("\t");
    s.term.expect("Namespaces (tab: nodes)");
    s.term.expect_gone("kube-system");
    s.term.send("0");
    s.term.expect_gone("pods of default only");
    s.term.send("\t");
    s.term.expect("kube-system");
}

/// A custom resource with printer columns, and one without the right to read
/// its definition.
const GEARS: &str = r#"
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: gears.demo.k9rs.dev}
spec:
  group: demo.k9rs.dev
  scope: Namespaced
  names: {plural: gears, singular: gear, kind: Gear, listKind: GearList}
  versions:
    - name: v1
      served: true
      storage: true
      additionalPrinterColumns:
        - {name: Ready, type: string, jsonPath: '.status.conditions[?(@.type=="Ready")].status'}
        - {name: Phase, type: string, jsonPath: .status.phase}
        - {name: Teeth, type: integer, jsonPath: .spec.teeth, priority: 1}
        - {name: Age, type: date, jsonPath: .metadata.creationTimestamp}
      schema: {openAPIV3Schema: {type: object, x-kubernetes-preserve-unknown-fields: true}}
"#;

/// Show `count` gears, change one `changes` times and return how many lists of
/// gears the server was asked for: to show them, and because of the changes.
fn gear_lists(count: usize, changes: usize, deny: &[&str]) -> Option<(u64, u64)> {
    let opts = Options {
        extra_fixtures: vec![GEARS.into()],
        deny: deny.iter().map(|d| (*d).to_owned()).collect(),
        ..Options::default()
    };
    let mut s = Session::start(opts, &[])?;
    s.term.expect("crashloop");
    let gears = s
        .api
        .store()
        .find("demo.k9rs.dev", "v1", "gears")
        .expect("gears");
    for i in 0..count {
        s.api
            .store()
            .create(
                &gears,
                Some("default"),
                json!({"metadata": {"name": format!("gear-{i:05}")},
                       "spec": {"teeth": 12},
                       "status": {"phase": "new",
                                  "conditions": [{"type": "Ready", "status": "True"}]}}),
            )
            .expect("create");
    }
    let lists = |s: &Session| {
        let counts = s.api.request_counts();
        counts
            .iter()
            .filter(|(k, _)| k.contains("gears"))
            .map(|(_, c)| c.list)
            .sum::<u64>()
    };
    s.term.send(":gears default\r");
    s.term.expect("gear-00000");
    s.term.send("/gear-00000\r");
    // The fake server's Table has `NAME` and `AGE` only.
    let columns = deny.is_empty();
    if columns {
        s.term.expect("new");
    }
    std::thread::sleep(Duration::from_secs(1));
    let shown = lists(&s);
    for i in 0..changes {
        s.api
            .store()
            .update(&gears, Some("default"), "gear-00000", |g| {
                g["status"]["phase"] = json!(format!("step-{i}"));
                Ok(())
            })
            .expect("update");
        if columns {
            s.term.expect(&format!("step-{i}"));
        } else {
            // Longer than a list takes and the interval between two.
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    std::thread::sleep(Duration::from_secs(1));
    if columns {
        // The definition's columns, `AGE` last; `TEETH` shows in wide mode.
        let screen = s.term.screen();
        let header = screen
            .lines()
            .find(|l| l.contains("NAME") && l.contains("PHASE"))
            .unwrap_or_else(|| panic!("no header in\n{screen}"));
        let words: Vec<_> = header
            .split(|c: char| !c.is_ascii_uppercase())
            .filter(|w| !w.is_empty())
            .collect();
        assert_eq!(words, ["NAME", "READY", "PHASE", "AGE"], "{screen}");
        assert!(screen.contains("True"), "{screen}");
    }
    Some((shown, lists(&s) - shown))
}

#[test]
fn custom_resources_follow_the_watch_without_listing_again() {
    let Some((_, again)) = gear_lists(3, 3, &[]) else {
        return;
    };
    assert_eq!(again, 0);
}

/// The measurement of docs/performance.md; without the right to read the
/// definition the server's Table is listed, as for every kind before.
#[test]
#[ignore = "a measurement: run with --ignored --nocapture"]
fn lists_of_a_large_custom_resource() {
    for (what, deny) in [
        ("watch and printer columns", &[][..]),
        ("server Table", &["get:customresourcedefinitions"][..]),
    ] {
        if let Some((shown, again)) = gear_lists(5000, 20, deny) {
            eprintln!("{what}: {shown} list requests to show, {again} more for 20 changes");
        }
    }
}
