//! Metrics input for the resource engine: plain data, supplied by the caller
//! (the data plane polls `metrics.k8s.io`; this crate never talks to the network).

use std::collections::{BTreeMap, HashMap};

use k9rs_core::Gvr;
use k9rs_core::{ObjectKey, Quantity};

/// One usage reading: CPU in cores, memory in bytes, both as [`Quantity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MetricsSample {
    /// CPU usage.
    pub cpu: Quantity,
    /// Memory usage.
    pub memory: Quantity,
}

impl MetricsSample {
    /// Sum of two samples.
    #[must_use]
    pub fn plus(self, o: Self) -> Self {
        Self {
            cpu: self.cpu.saturating_add(o.cpu),
            memory: self.memory.saturating_add(o.memory),
        }
    }
}

/// All metrics known for one table refresh.
#[derive(Debug, Default, Clone)]
pub struct MetricsSet {
    objects: HashMap<ObjectKey, MetricsSample>,
    containers: HashMap<ObjectKey, BTreeMap<String, MetricsSample>>,
    pod_counts: HashMap<String, usize>,
}

impl MetricsSet {
    /// Empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Usage of one object (node, or a pod when per-container data is unavailable).
    pub fn insert_object(&mut self, key: ObjectKey, sample: MetricsSample) {
        self.objects.insert(key, sample);
    }

    /// Per-container usage of one pod. The pod total is their sum.
    pub fn insert_pod_containers(
        &mut self,
        pod: ObjectKey,
        containers: impl IntoIterator<Item = (String, MetricsSample)>,
    ) {
        self.containers
            .insert(pod, containers.into_iter().collect());
    }

    /// Number of pods scheduled on a node (the `PODS` column).
    pub fn set_node_pod_count(&mut self, node: impl Into<String>, count: usize) {
        self.pod_counts.insert(node.into(), count);
    }

    /// Usage for an object: the pod sum if per-container data exists, else the object sample.
    pub fn sample(&self, key: &ObjectKey) -> Option<MetricsSample> {
        if let Some(cs) = self.containers.get(key) {
            return Some(
                cs.values()
                    .fold(MetricsSample::default(), |a, b| a.plus(*b)),
            );
        }
        self.objects.get(key).copied()
    }

    /// Usage for one container of a pod.
    pub fn container_sample(&self, pod: &ObjectKey, container: &str) -> Option<MetricsSample> {
        self.containers.get(pod)?.get(container).copied()
    }

    /// Pods on `node`, if known.
    pub fn node_pod_count(&self, node: &str) -> Option<usize> {
        self.pod_counts.get(node).copied()
    }
}

impl MetricsSample {
    /// From the quantity strings of `metrics.k8s.io`; unparsable values count as zero.
    pub fn parse(cpu: &str, memory: &str) -> Self {
        Self {
            cpu: cpu.parse().unwrap_or_default(),
            memory: memory.parse().unwrap_or_default(),
        }
    }
}

/// One `PodMetrics` as the entry of [`MetricsSet::insert_pod_containers`].
/// `containers` yields `(name, cpu, memory)`.
pub fn pod_usage<'a>(
    namespace: Option<String>,
    name: &str,
    containers: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
) -> (ObjectKey, Vec<(String, MetricsSample)>) {
    let containers = containers
        .into_iter()
        .map(|(n, cpu, memory)| (n.to_owned(), MetricsSample::parse(cpu, memory)))
        .collect();
    (ObjectKey::new(Gvr::pods(), namespace, name), containers)
}

/// One `NodeMetrics` as the entry of [`MetricsSet::insert_object`].
pub fn node_usage(name: &str, cpu: &str, memory: &str) -> (ObjectKey, MetricsSample) {
    (
        ObjectKey::new(Gvr::nodes(), None, name),
        MetricsSample::parse(cpu, memory),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_entries() {
        let (key, cs) = pod_usage(
            Some("ns".into()),
            "p",
            [("a", "10m", "1Ki"), ("b", "?", "")],
        );
        assert_eq!(key, ObjectKey::new(Gvr::pods(), Some("ns".into()), "p"));
        assert_eq!(cs[0].1.cpu, Quantity::from_milli(10));
        assert_eq!(cs[0].1.memory, Quantity::from_units(1024));
        assert_eq!(cs[1].1, MetricsSample::default());
        let (key, s) = node_usage("n1", "1", "2");
        assert_eq!(key, ObjectKey::new(Gvr::nodes(), None, "n1"));
        assert_eq!(s.cpu, Quantity::from_milli(1000));

        // A pod's sample is the sum of its containers'.
        let k = ObjectKey::new(Gvr::pods(), Some("ns".into()), "p");
        let s = |c, m| MetricsSample {
            cpu: Quantity::from_milli(c),
            memory: Quantity::from_units(m),
        };
        let mut set = MetricsSet::new();
        set.insert_pod_containers(
            k.clone(),
            [("a".into(), s(10, 100)), ("b".into(), s(5, 50))],
        );
        assert_eq!(set.sample(&k), Some(s(15, 150)));
        assert_eq!(set.container_sample(&k, "b"), Some(s(5, 50)));
        assert_eq!(set.container_sample(&k, "zz"), None);
    }
}
