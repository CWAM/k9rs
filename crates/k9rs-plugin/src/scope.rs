//! Scope matching: which resource views a plugin applies to (k9s `inScope`).

use std::collections::BTreeSet;

/// The scope value that matches every view.
pub const ALL_SCOPE: &str = "all";

/// Describes the view a plugin is being asked about.
#[derive(Debug, Clone, Copy)]
pub struct ScopeCtx<'a> {
    /// Plural resource name, e.g. `pods`.
    pub resource_plural: &'a str,
    /// Singular resource name, e.g. `pod`; empty when unknown.
    pub resource_singular: &'a str,
    /// Short names and user aliases that resolve to this resource.
    pub short_names: &'a [String],
    /// GVR string, e.g. `v1/pods`.
    pub gvr_string: &'a str,
    /// Whether this is the container list of a pod (scope `containers`).
    pub is_container_view: bool,
}

impl ScopeCtx<'_> {
    /// Every name a scope may use to refer to this view.
    pub fn aliases(&self) -> BTreeSet<&str> {
        let mut set: BTreeSet<&str> = self.short_names.iter().map(String::as_str).collect();
        for s in [
            self.resource_plural,
            self.resource_singular,
            self.gvr_string,
        ] {
            if !s.is_empty() {
                set.insert(s);
            }
        }
        if self.is_container_view {
            set.insert("containers");
        }
        set
    }
}

/// Whether a plugin with `scopes` applies to a view with `aliases`.
///
/// Like k9s, `all` matches everything, and there is no negation syntax.
pub fn scope_matches(scopes: &[String], aliases: &BTreeSet<&str>) -> bool {
    scopes.iter().any(|s| s == ALL_SCOPE) || scopes.iter().any(|s| aliases.contains(s.as_str()))
}

/// Whether two plugins could both apply to some view (static, alias-unaware).
pub fn scopes_overlap(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a.iter().any(|s| s == ALL_SCOPE)
        || b.iter().any(|s| s == ALL_SCOPE)
        || a.iter().any(|s| b.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn matches_plural_singular_short_names_gvr_and_containers() {
        let shorts = s(&["po", "dp"]);
        let pods = ScopeCtx {
            resource_plural: "pods",
            resource_singular: "pod",
            short_names: &shorts,
            gvr_string: "v1/pods",
            is_container_view: false,
        };
        let a = pods.aliases();
        assert!(scope_matches(&s(&["pods"]), &a));
        assert!(scope_matches(&s(&["pod"]), &a));
        assert!(scope_matches(&s(&["po"]), &a));
        assert!(scope_matches(&s(&["v1/pods"]), &a));
        assert!(!scope_matches(&s(&["containers"]), &a));
        assert!(!scope_matches(&s(&["deployments"]), &a));
        assert!(!scope_matches(&[], &a));
    }

    #[test]
    fn all_matches_everything_and_containers_view_adds_containers() {
        let none: Vec<String> = vec![];
        let ctx = ScopeCtx {
            resource_plural: "containers",
            resource_singular: "",
            short_names: &none,
            gvr_string: "",
            is_container_view: true,
        };
        let a = ctx.aliases();
        assert!(scope_matches(&s(&["containers"]), &a));
        assert!(scope_matches(&s(&["x", "all"]), &a));
        assert!(!a.contains(""));
    }

    #[test]
    fn overlap_is_symmetric_and_respects_all() {
        assert!(scopes_overlap(&s(&["pods", "po"]), &s(&["pods"])));
        assert!(!scopes_overlap(&s(&["pods"]), &s(&["containers"])));
        assert!(scopes_overlap(&s(&["all"]), &s(&["containers"])));
        assert!(!scopes_overlap(&s(&["all"]), &[]));
    }
}
