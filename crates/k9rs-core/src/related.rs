//! What `describe` shows besides the object itself. `k9rs-kube` fetches it,
//! `k9rs-resources` renders it.

use serde_json::Value;

/// Objects related to the one being described. `None` means "not fetched or not
/// readable", which is different from an empty list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Related {
    /// The object's events, oldest first.
    pub events: Vec<Value>,
    /// Why the events could not be read.
    pub events_error: Option<String>,
    /// Pods: those on a node, or those of a claim's namespace.
    pub pods: Option<Vec<Value>>,
    /// The `discovery.k8s.io/v1` slices of a service.
    pub endpoint_slices: Option<Vec<Value>>,
    /// A namespace's resource quotas.
    pub quotas: Vec<Value>,
    /// A namespace's limit ranges.
    pub limit_ranges: Vec<Value>,
}
