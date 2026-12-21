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
    fn default_scope_is_all_namespaces() {
        assert_eq!(Scope::default(), Scope::AllNamespaces);
    }
}
