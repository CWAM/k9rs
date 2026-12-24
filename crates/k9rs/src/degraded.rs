//! Limited-RBAC degraded mode: when a kind may not be listed cluster-wide, show
//! the namespaces the user *can* list it in (k9s #724, #2687).

use std::time::Duration;

use futures::future::join_all;
use k9rs_core::Gvr;
use k9rs_kube::AccessCache;

use crate::multi::Namespaces;

/// How long opening a table waits for an access review.
pub const PREFLIGHT: Duration = Duration::from_secs(1);

/// May `gvr` be listed in `namespace`? A review that fails or takes longer than
/// [`PREFLIGHT`] counts as yes: the API server stays the authority, and a slow
/// one must not hold the view back.
pub async fn may_list(access: &AccessCache, gvr: &Gvr, namespace: Option<&str>) -> bool {
    tokio::time::timeout(PREFLIGHT, access.can_i("list", gvr, namespace))
        .await
        .unwrap_or(true)
}

/// Marks the title of a table that shows less than was asked for.
pub const TITLE_MARK: &str = "⚠ limited by RBAC";

/// Namespaces worth asking about: the requested ones if several were chosen,
/// else the context's default and the favourites.
pub fn candidates(
    requested: &Namespaces,
    default_namespace: &str,
    favorites: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = match requested {
        Namespaces::Many(v) => v.clone(),
        Namespaces::One(_) => std::iter::once(default_namespace.to_owned())
            .chain(favorites.iter().cloned())
            .collect(),
    };
    let mut seen = std::collections::HashSet::new();
    out.retain(|n| !n.is_empty() && n != "all" && seen.insert(n.clone()));
    out
}

/// The candidates in which `gvr` may be listed, in order.
pub async fn listable(access: &AccessCache, gvr: &Gvr, candidates: &[String]) -> Vec<String> {
    let checks = candidates.iter().map(|n| may_list(access, gvr, Some(n)));
    candidates
        .iter()
        .zip(join_all(checks).await)
        .filter(|(_, ok)| *ok)
        .map(|(n, _)| n.clone())
        .collect()
}

/// What to show instead, or `None` when nothing is listable.
pub fn selection(mut allowed: Vec<String>) -> Option<Namespaces> {
    match allowed.len() {
        0 => None,
        1 => Some(k9rs_core::Scope::Namespace(allowed.remove(0)).into()),
        _ => Some(Namespaces::Many(allowed)),
    }
}

/// The message explaining a fallback.
pub fn fallback_message(resource: &str, allowed: &[String]) -> String {
    format!(
        "RBAC: you may not list {resource} cluster-wide; showing {}",
        allowed.join(", ")
    )
}

/// The message when there is nothing to fall back to.
pub fn forbidden_message(resource: &str, tried: &[String]) -> String {
    format!(
        "RBAC: you may not list {resource} cluster-wide or in {}; pick a namespace with :ns <name>",
        if tried.is_empty() {
            "any known namespace".to_owned()
        } else {
            tried.join(", ")
        }
    )
}

/// The message of a view of several kinds that leaves some out (`hidden`) or
/// shows some in fewer namespaces (`narrowed`, `resource (namespaces)`).
pub fn partial_message(hidden: &[String], narrowed: &[String]) -> Option<String> {
    let mut parts = Vec::new();
    if !hidden.is_empty() {
        parts.push(format!("you may not list {}", hidden.join(", ")));
    }
    if !narrowed.is_empty() {
        parts.push(format!("showing only {}", narrowed.join(", ")));
    }
    (!parts.is_empty()).then(|| format!("RBAC: {}", parts.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::Scope;

    #[test]
    fn candidates_are_the_default_and_favourites_without_repeats() {
        let all = Scope::AllNamespaces.into();
        let favs = ["team-a", "default", "all"].map(str::to_owned);
        assert_eq!(candidates(&all, "default", &favs), ["default", "team-a"]);
        let many = Namespaces::Many(vec!["x".into(), "y".into()]);
        assert_eq!(candidates(&many, "default", &favs), ["x", "y"]);
    }
}
