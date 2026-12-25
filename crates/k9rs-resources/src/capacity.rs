//! Cluster capacity accounting (the `kube-capacity` view).
//!
//! [`CapacityReport::build`] folds raw `Node` and `Pod` objects (plus optional
//! usage metrics) into per-node, per-namespace and cluster-wide totals:
//!
//! * **allocatable** — `status.allocatable` of each node;
//! * **requests / limits** — the *effective* pod request, using the Kubernetes
//!   rule for init containers (see [`effective_pod_resources`]), summed per node
//!   or per namespace;
//! * **usage** — from [`MetricsSet`] when metrics were supplied;
//! * **pods** — non-terminated pods scheduled on the node, against the node's
//!   `allocatable.pods`.
//!
//! Terminated pods (`Succeeded` / `Failed`) reserve nothing and are skipped.
//! Pods that are not yet bound to a node count towards their namespace but not
//! towards any node or the cluster totals, because the scheduler has not placed
//! them anywhere yet.
//!
//! Like the rest of this crate there is no network access: inputs are plain
//! [`serde_json::Value`]s and [`MetricsSet`]s supplied by the data plane.

use std::collections::BTreeMap;
use std::sync::Arc;

use k9rs_core::table::{Align, ColumnKind, ColumnSpec, Health, Labels, Row};
use k9rs_core::{CellValue, Gvr, ObjectKey, Quantity};
use serde_json::Value;

use crate::funcs::util::{arr_at, qty_at, str_at};
use crate::metrics::MetricsSet;

/// CPU and memory amounts, the two resources k9rs reports on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Amounts {
    /// CPU.
    pub cpu: Quantity,
    /// Memory.
    pub memory: Quantity,
}

/// Percentages of one [`Amounts`] relative to a whole. `None` when the whole is zero.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Percents {
    /// CPU percentage.
    pub cpu: Option<f64>,
    /// Memory percentage.
    pub memory: Option<f64>,
}

impl Amounts {
    /// Sum, saturating at the quantity bounds.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.saturating_add(other.cpu),
            memory: self.memory.saturating_add(other.memory),
        }
    }

    /// Componentwise maximum.
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self {
            cpu: self.cpu.max(other.cpu),
            memory: self.memory.max(other.memory),
        }
    }

    /// `self` as a percentage of `whole`, per resource.
    #[must_use]
    pub fn percent_of(self, whole: Self) -> Percents {
        Percents {
            cpu: self.cpu.percent_of(whole.cpu),
            memory: self.memory.percent_of(whole.memory),
        }
    }
}

/// Capacity of one node and what is committed on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCapacity {
    /// Node name.
    pub name: String,
    /// `status.allocatable` (cpu and memory).
    pub allocatable: Amounts,
    /// `status.allocatable.pods`.
    pub pods_allocatable: usize,
    /// Non-terminated pods bound to this node.
    pub pods: usize,
    /// Sum of effective pod requests on this node.
    pub requests: Amounts,
    /// Sum of effective pod limits on this node.
    pub limits: Amounts,
    /// Node usage from metrics, `None` when no node metric is known.
    pub usage: Option<Amounts>,
}

/// Requests, limits and usage aggregated over one namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceCapacity {
    /// Namespace name.
    pub namespace: String,
    /// Non-terminated pods in the namespace, scheduled or not.
    pub pods: usize,
    /// Sum of effective pod requests.
    pub requests: Amounts,
    /// Sum of effective pod limits.
    pub limits: Amounts,
    /// Sum of the pod usage that is known; `None` when no metrics were supplied.
    pub usage: Option<Amounts>,
}

/// Cluster-wide totals over all nodes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClusterTotals {
    /// Sum of node allocatable.
    pub allocatable: Amounts,
    /// Sum of allocatable pod slots.
    pub pods_allocatable: usize,
    /// Sum of node requests.
    pub requests: Amounts,
    /// Sum of node limits.
    pub limits: Amounts,
    /// Sum of known node usage; `None` when no node metric is known.
    pub usage: Option<Amounts>,
    /// Sum of pods bound to a node.
    pub pods: usize,
}

/// The full capacity picture for one refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapacityReport {
    /// One entry per node, in input order.
    pub nodes: Vec<NodeCapacity>,
    /// One entry per namespace that has a non-terminated pod, sorted by name.
    pub namespaces: Vec<NamespaceCapacity>,
    /// Totals over `nodes`.
    pub totals: ClusterTotals,
}

/// Effective request or limit of one pod.
///
/// Follows the Kubernetes rule: with `S` the sidecars (init containers with
/// `restartPolicy: Always`) and `A` the app containers,
/// `effective = max(max_i(init_i + sum of sidecars declared before init_i), sum(A) + sum(S))`.
/// `section` is `"requests"` or `"limits"`.
pub fn effective_pod_resources(pod: &Value, section: &str) -> Amounts {
    let res = |c: &Value| container_amounts(c, section);
    let apps = arr_at(pod, "/spec/containers")
        .iter()
        .fold(Amounts::default(), |acc, c| acc.plus(res(c)));

    let mut sidecars = Amounts::default();
    let mut init_peak = Amounts::default();
    for c in arr_at(pod, "/spec/initContainers") {
        let r = res(c);
        if is_sidecar(c) {
            sidecars = sidecars.plus(r);
        } else {
            init_peak = init_peak.max(r.plus(sidecars));
        }
    }
    init_peak.max(apps.plus(sidecars))
}

fn is_sidecar(container: &Value) -> bool {
    str_at(container, "/restartPolicy") == "Always"
}

fn container_amounts(container: &Value, section: &str) -> Amounts {
    let base = format!("/resources/{section}");
    Amounts {
        cpu: qty_at(container, &format!("{base}/cpu")),
        memory: qty_at(container, &format!("{base}/memory")),
    }
}

fn is_terminated(pod: &Value) -> bool {
    matches!(str_at(pod, "/status/phase"), "Succeeded" | "Failed")
}

fn allocatable_of(node: &Value) -> (Amounts, usize) {
    let amounts = Amounts {
        cpu: qty_at(node, "/status/allocatable/cpu"),
        memory: qty_at(node, "/status/allocatable/memory"),
    };
    let pods = usize::try_from(qty_at(node, "/status/allocatable/pods").as_bytes()).unwrap_or(0);
    (amounts, pods)
}

fn pod_usage(metrics: Option<&MetricsSet>, pod: &Value) -> Option<Amounts> {
    let key = ObjectKey::from_value(&Arc::new(pods_gvr()), pod)?;
    metrics?.sample(&key).map(|s| Amounts {
        cpu: s.cpu,
        memory: s.memory,
    })
}

fn pods_gvr() -> Gvr {
    Gvr::core("v1", "pods")
}

fn nodes_gvr() -> Gvr {
    Gvr::core("v1", "nodes")
}

impl CapacityReport {
    /// Build the report from raw `Node` and `Pod` objects and optional metrics.
    ///
    /// Malformed quantities count as zero rather than failing the whole report.
    pub fn build(nodes: &[Value], pods: &[Value], metrics: Option<&MetricsSet>) -> Self {
        let live: Vec<&Value> = pods.iter().filter(|p| !is_terminated(p)).collect();

        // node name -> (pods, requests, limits)
        let mut node_pods: BTreeMap<&str, (usize, Amounts, Amounts)> = BTreeMap::new();
        let mut ns_map: BTreeMap<&str, NamespaceCapacity> = BTreeMap::new();

        for pod in &live {
            let ns = str_at(pod, "/metadata/namespace");
            let requests = effective_pod_resources(pod, "requests");
            let limits = effective_pod_resources(pod, "limits");
            let usage = pod_usage(metrics, pod);

            let entry = ns_map.entry(ns).or_insert_with(|| NamespaceCapacity {
                namespace: ns.to_owned(),
                pods: 0,
                requests: Amounts::default(),
                limits: Amounts::default(),
                usage: metrics.map(|_| Amounts::default()),
            });
            entry.pods += 1;
            entry.requests = entry.requests.plus(requests);
            entry.limits = entry.limits.plus(limits);
            if let (Some(total), Some(u)) = (entry.usage.as_mut(), usage) {
                *total = total.plus(u);
            }

            let node = str_at(pod, "/spec/nodeName");
            if !node.is_empty() {
                let slot = node_pods.entry(node).or_default();
                slot.0 += 1;
                slot.1 = slot.1.plus(requests);
                slot.2 = slot.2.plus(limits);
            }
        }

        let node_caps: Vec<NodeCapacity> = nodes
            .iter()
            .map(|node| {
                let name = str_at(node, "/metadata/name").to_owned();
                let (allocatable, pods_allocatable) = allocatable_of(node);
                let (count, requests, limits) =
                    node_pods.get(name.as_str()).copied().unwrap_or_default();
                let usage = metrics.and_then(|m| {
                    m.sample(&ObjectKey::new(nodes_gvr(), None, name.clone()))
                        .map(|s| Amounts {
                            cpu: s.cpu,
                            memory: s.memory,
                        })
                });
                NodeCapacity {
                    name,
                    allocatable,
                    pods_allocatable,
                    pods: count,
                    requests,
                    limits,
                    usage,
                }
            })
            .collect();

        let totals = node_caps.iter().fold(ClusterTotals::default(), |mut t, n| {
            t.allocatable = t.allocatable.plus(n.allocatable);
            t.pods_allocatable += n.pods_allocatable;
            t.requests = t.requests.plus(n.requests);
            t.limits = t.limits.plus(n.limits);
            t.pods += n.pods;
            t.usage = match (t.usage, n.usage) {
                (Some(a), Some(b)) => Some(a.plus(b)),
                (None, Some(b)) => Some(b),
                (a, None) => a,
            };
            t
        });

        Self {
            nodes: node_caps,
            namespaces: ns_map.into_values().collect(),
            totals,
        }
    }

    /// Keep usage only for the nodes that run a counted pod, and total it
    /// over those: for a report of some namespaces, what their nodes use.
    pub fn usage_of_occupied_nodes_only(&mut self) {
        for n in &mut self.nodes {
            if n.pods == 0 {
                n.usage = None;
            }
        }
        self.totals.usage = self
            .nodes
            .iter()
            .filter_map(|n| n.usage)
            .reduce(Amounts::plus);
    }

    /// Column layout for [`node_rows`](Self::node_rows).
    pub fn node_columns() -> Vec<ColumnSpec> {
        let num = |name: &str, kind: ColumnKind| ColumnSpec {
            name: name.into(),
            wide: false,
            align: Align::Right,
            kind,
        };
        vec![
            ColumnSpec::text("NODE"),
            num("CPU REQ", ColumnKind::Cpu),
            num("CPU REQ%", ColumnKind::Percent),
            num("CPU LIM", ColumnKind::Cpu),
            num("CPU LIM%", ColumnKind::Percent),
            num("CPU USE", ColumnKind::Cpu),
            num("CPU USE%", ColumnKind::Percent),
            num("MEM REQ", ColumnKind::Memory),
            num("MEM REQ%", ColumnKind::Percent),
            num("MEM LIM", ColumnKind::Memory),
            num("MEM LIM%", ColumnKind::Percent),
            num("MEM USE", ColumnKind::Memory),
            num("MEM USE%", ColumnKind::Percent),
            num("PODS", ColumnKind::Int),
        ]
    }

    /// One table row per node, matching [`node_columns`](Self::node_columns).
    /// Rows whose requests exceed allocatable in either resource are `Warn`.
    pub fn node_rows(&self) -> Vec<Row> {
        self.nodes
            .iter()
            .map(|n| {
                let req = n.requests.percent_of(n.allocatable);
                let over =
                    req.cpu.is_some_and(|p| p > 100.0) || req.memory.is_some_and(|p| p > 100.0);
                let usage = n.usage;
                let usage_pct = usage.map(|u| u.percent_of(n.allocatable));
                let lim_pct = n.limits.percent_of(n.allocatable);
                let cells = vec![
                    CellValue::Text(n.name.clone()),
                    CellValue::Cpu(n.requests.cpu),
                    opt_pct(req.cpu),
                    CellValue::Cpu(n.limits.cpu),
                    opt_pct(lim_pct.cpu),
                    opt_amount(usage.map(|a| a.cpu), CellValue::Cpu),
                    opt_pct(usage_pct.and_then(|p| p.cpu)),
                    CellValue::Memory(n.requests.memory),
                    opt_pct(req.memory),
                    CellValue::Memory(n.limits.memory),
                    opt_pct(lim_pct.memory),
                    opt_amount(usage.map(|a| a.memory), CellValue::Memory),
                    opt_pct(usage_pct.and_then(|p| p.memory)),
                    CellValue::Int(i64::try_from(n.pods).unwrap_or(i64::MAX)),
                ];
                Row {
                    key: ObjectKey::new(nodes_gvr(), None, n.name.clone()),
                    cells,
                    health: if over { Health::Warn } else { Health::Ok },
                    labels: Labels::default(),
                }
            })
            .collect()
    }

    /// Column layout for [`namespace_rows`](Self::namespace_rows).
    pub fn namespace_columns() -> Vec<ColumnSpec> {
        let num = |name: &str, kind: ColumnKind| ColumnSpec {
            name: name.into(),
            wide: false,
            align: Align::Right,
            kind,
        };
        vec![
            ColumnSpec::text("NAMESPACE"),
            num("CPU REQ", ColumnKind::Cpu),
            num("CPU LIM", ColumnKind::Cpu),
            num("CPU USE", ColumnKind::Cpu),
            num("MEM REQ", ColumnKind::Memory),
            num("MEM LIM", ColumnKind::Memory),
            num("MEM USE", ColumnKind::Memory),
            num("PODS", ColumnKind::Int),
        ]
    }

    /// One table row per namespace, matching [`namespace_columns`](Self::namespace_columns).
    pub fn namespace_rows(&self) -> Vec<Row> {
        self.namespaces
            .iter()
            .map(|ns| {
                let usage = ns.usage;
                let cells = vec![
                    CellValue::Text(ns.namespace.clone()),
                    CellValue::Cpu(ns.requests.cpu),
                    CellValue::Cpu(ns.limits.cpu),
                    opt_amount(usage.map(|a| a.cpu), CellValue::Cpu),
                    CellValue::Memory(ns.requests.memory),
                    CellValue::Memory(ns.limits.memory),
                    opt_amount(usage.map(|a| a.memory), CellValue::Memory),
                    CellValue::Int(i64::try_from(ns.pods).unwrap_or(i64::MAX)),
                ];
                Row {
                    key: ObjectKey::new(Gvr::core("v1", "namespaces"), None, ns.namespace.clone()),
                    cells,
                    health: Health::Ok,
                    labels: Labels::default(),
                }
            })
            .collect()
    }
}

fn opt_amount(q: Option<Quantity>, wrap: fn(Quantity) -> CellValue) -> CellValue {
    q.map_or(CellValue::Missing, wrap)
}

fn opt_pct(p: Option<f64>) -> CellValue {
    p.map_or(CellValue::Missing, CellValue::Percent)
}

#[cfg(test)]
mod tests {
    use k9rs_core::Quantity;
    use serde_json::json;

    use super::*;
    use crate::metrics::MetricsSample;

    fn q(s: &str) -> Quantity {
        Quantity::parse(s).expect("valid fixture quantity")
    }

    fn node(name: &str, cpu: &str, mem: &str, pods: &str) -> Value {
        json!({
            "metadata": {"name": name},
            "status": {"allocatable": {"cpu": cpu, "memory": mem, "pods": pods}}
        })
    }

    fn pod(ns: &str, name: &str, node: Option<&str>, phase: &str, containers: &Value) -> Value {
        let mut p = json!({
            "metadata": {"namespace": ns, "name": name},
            "status": {"phase": phase},
            "spec": {"containers": containers}
        });
        if let Some(n) = node {
            p["spec"]["nodeName"] = json!(n);
        }
        p
    }

    fn res(cpu: &str, mem: &str) -> Value {
        json!({"resources": {"requests": {"cpu": cpu, "memory": mem}, "limits": {"cpu": cpu, "memory": mem}}})
    }

    #[test]
    fn scoped_usage_is_that_of_the_nodes_in_use() {
        let nodes = [node("a", "4", "8Gi", "10"), node("b", "4", "8Gi", "10")];
        let pods = [pod(
            "ns",
            "p",
            Some("a"),
            "Running",
            &json!([res("1", "1Gi")]),
        )];
        let mut set = MetricsSet::new();
        for (name, cpu) in [("a", "1"), ("b", "2")] {
            set.insert_object(
                ObjectKey::new(nodes_gvr(), None, name),
                MetricsSample::parse(cpu, "1Gi"),
            );
        }
        let mut report = CapacityReport::build(&nodes, &pods, Some(&set));
        report.usage_of_occupied_nodes_only();
        assert!(report.nodes[0].usage.is_some());
        assert!(report.nodes[1].usage.is_none());
        assert_eq!(report.totals.usage.map(|u| u.cpu), Some(q("1")));
    }

    #[test]
    fn effective_is_sum_of_app_containers_without_init() {
        let p = pod(
            "ns",
            "p",
            None,
            "Running",
            &json!([res("100m", "64Mi"), res("250m", "128Mi")]),
        );
        let r = effective_pod_resources(&p, "requests");
        assert_eq!(r.cpu, q("350m"));
        assert_eq!(r.memory, q("192Mi"));
    }

    #[test]
    fn effective_uses_largest_init_container_when_it_dominates() {
        // A 2-core init container runs alone before the 300m app: the pod reserves 2 cores.
        let mut p = pod("ns", "p", None, "Running", &json!([res("300m", "100Mi")]));
        p["spec"]["initContainers"] = json!([res("2", "1Gi"), res("500m", "512Mi")]);
        let r = effective_pod_resources(&p, "requests");
        assert_eq!(r.cpu, q("2"));
        assert_eq!(r.memory, q("1Gi"));
    }

    #[test]
    fn effective_adds_sidecars_to_init_and_steady_state() {
        // Sidecar (restartPolicy Always) of 200m runs for the whole pod life:
        // init peak = 1 core init + 200m sidecar started before it = 1.2 cores;
        // steady = 500m app + 200m sidecar = 700m. The maximum is 1.2 cores.
        let mut p = pod("ns", "p", None, "Running", &json!([res("500m", "0")]));
        p["spec"]["initContainers"] = json!([
            {"restartPolicy": "Always", "resources": {"requests": {"cpu": "200m"}}},
            {"resources": {"requests": {"cpu": "1"}}}
        ]);
        assert_eq!(effective_pod_resources(&p, "requests").cpu, q("1200m"));

        // With a large app container the steady state wins.
        p["spec"]["containers"] = json!([res("3", "0")]);
        assert_eq!(effective_pod_resources(&p, "requests").cpu, q("3200m"));
    }

    #[test]
    fn effective_limits_follow_the_same_rule() {
        let mut p = pod("ns", "p", None, "Running", &json!([res("100m", "1Mi")]));
        p["spec"]["initContainers"] = json!([{"resources": {"limits": {"cpu": "4"}}}]);
        assert_eq!(effective_pod_resources(&p, "limits").cpu, q("4"));
    }

    #[test]
    fn report_sums_nodes_namespaces_and_skips_terminated_pods() {
        let nodes = [node("n1", "4", "8Gi", "110"), node("n2", "2", "4Gi", "110")];
        let pods = [
            pod("a", "web", Some("n1"), "Running", &json!([res("1", "1Gi")])),
            pod(
                "a",
                "job",
                Some("n1"),
                "Succeeded",
                &json!([res("3", "3Gi")]),
            ),
            pod(
                "b",
                "db",
                Some("n2"),
                "Running",
                &json!([res("500m", "2Gi")]),
            ),
            pod("b", "pending", None, "Pending", &json!([res("1", "1Gi")])),
        ];
        let r = CapacityReport::build(&nodes, &pods, None);

        let n1 = &r.nodes[0];
        assert_eq!(n1.name, "n1");
        assert_eq!(n1.pods, 1, "succeeded pod is not counted");
        assert_eq!(n1.requests.cpu, q("1"));
        assert_eq!(n1.requests.memory, q("1Gi"));
        assert_eq!(n1.pods_allocatable, 110);
        assert_eq!(n1.usage, None);

        // Unscheduled pod counts for its namespace, not for any node.
        assert_eq!(r.namespaces.len(), 2);
        let b = r
            .namespaces
            .iter()
            .find(|n| n.namespace == "b")
            .expect("ns b");
        assert_eq!(b.pods, 2);
        assert_eq!(b.requests.cpu, q("1500m"));
        assert_eq!(b.usage, None);

        assert_eq!(r.totals.requests.cpu, q("1500m"));
        assert_eq!(r.totals.allocatable.cpu, q("6"));
        assert_eq!(r.totals.pods, 2);
        assert_eq!(r.totals.pods_allocatable, 220);
    }

    #[test]
    fn percentages_are_relative_to_allocatable() {
        let alloc = Amounts {
            cpu: q("4"),
            memory: q("8Gi"),
        };
        let req = Amounts {
            cpu: q("1"),
            memory: q("2Gi"),
        };
        let p = req.percent_of(alloc);
        assert_eq!(p.cpu, Some(25.0));
        assert_eq!(p.memory, Some(25.0));
        let zero = req.percent_of(Amounts::default());
        assert_eq!(
            zero,
            Percents {
                cpu: None,
                memory: None
            }
        );
    }

    #[test]
    fn usage_comes_from_metrics_when_supplied() {
        let nodes = [node("n1", "4", "8Gi", "110")];
        let pods = [pod(
            "a",
            "web",
            Some("n1"),
            "Running",
            &json!([res("1", "1Gi")]),
        )];
        let mut m = MetricsSet::new();
        let pod_key = ObjectKey::new(Gvr::core("v1", "pods"), Some("a".into()), "web");
        m.insert_object(
            pod_key,
            MetricsSample {
                cpu: q("750m"),
                memory: q("512Mi"),
            },
        );
        m.insert_object(
            ObjectKey::new(Gvr::core("v1", "nodes"), None, "n1"),
            MetricsSample {
                cpu: q("2"),
                memory: q("4Gi"),
            },
        );
        let r = CapacityReport::build(&nodes, &pods, Some(&m));
        assert_eq!(
            r.nodes[0].usage,
            Some(Amounts {
                cpu: q("2"),
                memory: q("4Gi")
            })
        );
        assert_eq!(
            r.namespaces[0].usage,
            Some(Amounts {
                cpu: q("750m"),
                memory: q("512Mi")
            })
        );
        assert_eq!(
            r.totals.usage,
            Some(Amounts {
                cpu: q("2"),
                memory: q("4Gi")
            })
        );
    }

    #[test]
    fn rows_match_columns_and_flag_overcommit() {
        let nodes = [node("hot", "1", "1Gi", "10")];
        let pods = [pod(
            "a",
            "big",
            Some("hot"),
            "Running",
            &json!([res("2", "100Mi")]),
        )];
        let r = CapacityReport::build(&nodes, &pods, None);
        let cols = CapacityReport::node_columns();
        let rows = r.node_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells.len(), cols.len());
        assert_eq!(rows[0].health, Health::Warn);
        assert_eq!(rows[0].cells[1], CellValue::Cpu(q("2")));
        assert_eq!(rows[0].cells[2], CellValue::Percent(200.0));
        assert_eq!(rows[0].cells[5], CellValue::Missing);
        assert_eq!(cols[1].kind, ColumnKind::Cpu);
        assert_eq!(cols[2].kind, ColumnKind::Percent);

        let ns_rows = r.namespace_rows();
        assert_eq!(
            ns_rows[0].cells.len(),
            CapacityReport::namespace_columns().len()
        );
    }
}
