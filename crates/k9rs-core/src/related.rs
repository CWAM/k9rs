//! What `describe` and `why` show besides the object itself. `k9rs-kube`
//! fetches it, `k9rs-resources` renders it.

use serde_json::Value;

/// Objects related to the one being described. `None` means "not fetched or not
/// readable", which is different from an empty list; the `*_error` fields say
/// why a list that was asked for could not be read (`"forbidden"` for a `403`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Related {
    /// The object's events, oldest first.
    pub events: Vec<Value>,
    /// Why the events could not be read.
    pub events_error: Option<String>,
    /// Pods: those on a node, those of a claim's namespace, or those a
    /// controller's selector matches.
    pub pods: Option<Vec<Value>>,
    /// Why [`Self::pods`] could not be read.
    pub pods_error: Option<String>,
    /// The `discovery.k8s.io/v1` slices of a service, or of the services an
    /// ingress names.
    pub endpoint_slices: Option<Vec<Value>>,
    /// Why [`Self::endpoint_slices`] could not be read.
    pub endpoint_slices_error: Option<String>,
    /// A namespace's resource quotas.
    pub quotas: Vec<Value>,
    /// A namespace's limit ranges.
    pub limit_ranges: Vec<Value>,
    /// The replica sets a deployment's selector matches.
    pub replica_sets: Option<Vec<Value>>,
    /// The services an ingress names that exist.
    pub services: Option<Vec<Value>>,
    /// A node's lease (`kube-node-lease`).
    pub lease: Option<Value>,
    /// The jobs of a cron job's namespace (`why` keeps those it owns).
    pub jobs: Option<Vec<Value>>,
    /// Why [`Self::jobs`] could not be read.
    pub jobs_error: Option<String>,
}
