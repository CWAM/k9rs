//! Resource identity ([`Gvr`]) and listing [`Scope`].

use std::fmt;
use std::str::FromStr;

use crate::error::Error;

/// Group / version / resource (plural, lower case), e.g. `apps/v1/deployments`.
///
/// The core group has an empty `group` and displays as `v1/pods`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Gvr {
    /// API group, empty for the core group.
    pub group: String,
    /// API version, e.g. `v1`.
    pub version: String,
    /// Plural resource name, e.g. `pods`.
    pub resource: String,
}

impl Gvr {
    /// Build a [`Gvr`] from its three parts.
    pub fn new(
        group: impl Into<String>,
        version: impl Into<String>,
        resource: impl Into<String>,
    ) -> Self {
        Self {
            group: group.into(),
            version: version.into(),
            resource: resource.into(),
        }
    }

    /// Shorthand for a core-group resource such as `v1/pods`.
    pub fn core(version: impl Into<String>, resource: impl Into<String>) -> Self {
        Self::new("", version, resource)
    }

    /// Same group and version, different resource (alias-friendly:
    /// `Gvr::deployments().with_resource("replicasets")`).
    #[must_use]
    pub fn with_resource(&self, resource: impl Into<String>) -> Self {
        Self::new(self.group.clone(), self.version.clone(), resource)
    }

    /// `true` for the core (empty) API group.
    pub fn is_core(&self) -> bool {
        self.group.is_empty()
    }

    /// Well-known `v1/pods`.
    pub fn pods() -> Self {
        Self::core("v1", "pods")
    }

    /// Well-known `v1/services`.
    pub fn services() -> Self {
        Self::core("v1", "services")
    }

    /// Well-known `v1/nodes`.
    pub fn nodes() -> Self {
        Self::core("v1", "nodes")
    }

    /// Well-known `v1/namespaces`.
    pub fn namespaces() -> Self {
        Self::core("v1", "namespaces")
    }

    /// Well-known `v1/events`.
    pub fn events() -> Self {
        Self::core("v1", "events")
    }

    /// Well-known `v1/secrets`.
    pub fn secrets() -> Self {
        Self::core("v1", "secrets")
    }

    /// Well-known `v1/configmaps`.
    pub fn configmaps() -> Self {
        Self::core("v1", "configmaps")
    }

    /// Well-known `v1/serviceaccounts`.
    pub fn serviceaccounts() -> Self {
        Self::core("v1", "serviceaccounts")
    }

    /// Well-known `v1/persistentvolumes`.
    pub fn persistentvolumes() -> Self {
        Self::core("v1", "persistentvolumes")
    }

    /// Well-known `v1/persistentvolumeclaims`.
    pub fn persistentvolumeclaims() -> Self {
        Self::core("v1", "persistentvolumeclaims")
    }

    /// Well-known `v1/endpoints`.
    pub fn endpoints() -> Self {
        Self::core("v1", "endpoints")
    }

    /// Well-known `apps/v1/deployments`.
    pub fn deployments() -> Self {
        Self::new("apps", "v1", "deployments")
    }

    /// Well-known `apps/v1/replicasets`.
    pub fn replicasets() -> Self {
        Self::new("apps", "v1", "replicasets")
    }

    /// Well-known `apps/v1/statefulsets`.
    pub fn statefulsets() -> Self {
        Self::new("apps", "v1", "statefulsets")
    }

    /// Well-known `apps/v1/daemonsets`.
    pub fn daemonsets() -> Self {
        Self::new("apps", "v1", "daemonsets")
    }

    /// Well-known `batch/v1/jobs`.
    pub fn jobs() -> Self {
        Self::new("batch", "v1", "jobs")
    }

    /// Well-known `batch/v1/cronjobs`.
    pub fn cronjobs() -> Self {
        Self::new("batch", "v1", "cronjobs")
    }

    /// Well-known `networking.k8s.io/v1/ingresses`.
    pub fn ingresses() -> Self {
        Self::new("networking.k8s.io", "v1", "ingresses")
    }

    /// Well-known `networking.k8s.io/v1/networkpolicies`.
    pub fn networkpolicies() -> Self {
        Self::new("networking.k8s.io", "v1", "networkpolicies")
    }

    /// Well-known `storage.k8s.io/v1/storageclasses`.
    pub fn storageclasses() -> Self {
        Self::new("storage.k8s.io", "v1", "storageclasses")
    }

    /// Well-known `apiextensions.k8s.io/v1/customresourcedefinitions`.
    pub fn crds() -> Self {
        Self::new("apiextensions.k8s.io", "v1", "customresourcedefinitions")
    }

    /// Every well-known resource above, in a stable order.
    pub fn well_known() -> Vec<Self> {
        vec![
            Self::pods(),
            Self::services(),
            Self::nodes(),
            Self::namespaces(),
            Self::events(),
            Self::secrets(),
            Self::configmaps(),
            Self::serviceaccounts(),
            Self::persistentvolumes(),
            Self::persistentvolumeclaims(),
            Self::endpoints(),
            Self::deployments(),
            Self::replicasets(),
            Self::statefulsets(),
            Self::daemonsets(),
            Self::jobs(),
            Self::cronjobs(),
            Self::ingresses(),
            Self::networkpolicies(),
            Self::storageclasses(),
            Self::crds(),
        ]
    }

    /// `apiVersion` as it appears in manifests: `v1` or `apps/v1`.
    pub fn api_version(&self) -> String {
        if self.group.is_empty() {
            self.version.clone()
        } else {
            format!("{}/{}", self.group, self.version)
        }
    }
}

impl fmt::Display for Gvr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.group.is_empty() {
            write!(f, "{}/{}", self.version, self.resource)
        } else {
            write!(f, "{}/{}/{}", self.group, self.version, self.resource)
        }
    }
}

impl FromStr for Gvr {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let parts: Vec<&str> = s.split('/').collect();
        if parts.iter().any(|p| p.is_empty()) {
            return Err(Error::InvalidGvr(s.to_owned()));
        }
        match parts.as_slice() {
            [v, r] => Ok(Self::core(*v, *r)),
            [g, v, r] => Ok(Self::new(*g, *v, *r)),
            _ => Err(Error::InvalidGvr(s.to_owned())),
        }
    }
}

/// Which namespaces a list or watch covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Scope {
    /// Cluster-scoped resources (nodes, namespaces, CRDs…).
    Cluster,
    /// A single namespace.
    Namespace(String),
    /// Every namespace the user can see.
    #[default]
    AllNamespaces,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_core_and_grouped() {
        assert_eq!(Gvr::core("v1", "pods").to_string(), "v1/pods");
        assert_eq!(
            Gvr::new("apps", "v1", "deployments").to_string(),
            "apps/v1/deployments"
        );
    }

    #[test]
    fn parse_roundtrip() {
        for s in [
            "v1/pods",
            "apps/v1/deployments",
            "metrics.k8s.io/v1beta1/nodes",
        ] {
            let g: Gvr = s.parse().unwrap();
            assert_eq!(g.to_string(), s);
        }
        let g: Gvr = "v1/pods".parse().unwrap();
        assert_eq!(g.group, "");
        assert_eq!(g.api_version(), "v1");
        assert_eq!(
            "apps/v1/deployments".parse::<Gvr>().unwrap().api_version(),
            "apps/v1"
        );
    }

    #[test]
    fn parse_rejects_garbage() {
        for s in ["", "pods", "a/b/c/d", "/v1/pods", "v1//pods", "v1/"] {
            assert!(s.parse::<Gvr>().is_err(), "{s:?} should fail");
        }
    }

    #[test]
    fn well_known_constructors() {
        assert_eq!(Gvr::pods().to_string(), "v1/pods");
        assert_eq!(
            Gvr::crds().to_string(),
            "apiextensions.k8s.io/v1/customresourcedefinitions"
        );
        assert_eq!(
            Gvr::deployments().with_resource("replicasets"),
            Gvr::replicasets()
        );
        assert!(Gvr::nodes().is_core() && !Gvr::jobs().is_core());
        for g in Gvr::well_known() {
            assert_eq!(g.to_string().parse::<Gvr>().unwrap(), g);
        }
        let all = Gvr::well_known();
        let uniq: std::collections::HashSet<_> = all.iter().collect();
        assert_eq!(uniq.len(), all.len());
    }

    #[test]
    fn default_scope_is_all_namespaces() {
        assert_eq!(Scope::default(), Scope::AllNamespaces);
    }
}
