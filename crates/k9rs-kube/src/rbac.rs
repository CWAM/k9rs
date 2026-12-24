//! Cached `SelfSubjectAccessReview` answers, and noticing when they change.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::stream::{self, StreamExt};

use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
    SubjectAccessReviewStatus,
};

use k9rs_core::{ConnState, Gvr, Scope, WatchEvent};
use kube::Client;
use kube::api::{Api, PostParams};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::error::{Error, Result};
use crate::reflector::{ReflectorManager, SharedSubscription};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AccessKey {
    verb: String,
    gvr: Gvr,
    namespace: Option<String>,
}

/// Split `pods/exec` into `("pods", Some("exec"))`. The API server matches
/// `resource` and `subresource` separately, so `resource: "pods/exec"` would be
/// checked against a resource that does not exist and never match a rule.
fn split_subresource(resource: &str) -> (&str, Option<&str>) {
    match resource.split_once('/') {
        Some((r, sub)) => (r, Some(sub)),
        None => (resource, None),
    }
}

/// The `SelfSubjectAccessReview` asking whether `verb` on `gvr` is allowed.
fn review_for(verb: &str, gvr: &Gvr, namespace: Option<&str>) -> SelfSubjectAccessReview {
    let (resource, subresource) = split_subresource(&gvr.resource);
    SelfSubjectAccessReview {
        spec: SelfSubjectAccessReviewSpec {
            resource_attributes: Some(ResourceAttributes {
                verb: Some(verb.to_owned()),
                group: Some(gvr.group.clone()),
                version: Some(gvr.version.clone()),
                resource: Some(resource.to_owned()),
                subresource: subresource.map(str::to_owned),
                namespace: namespace.map(str::to_owned),
                ..ResourceAttributes::default()
            }),
            non_resource_attributes: None,
        },
        ..SelfSubjectAccessReview::default()
    }
}

/// Ask the API server whether the current user may `verb` `gvr` (in
/// `namespace`, `None` = cluster-wide). Uncached and fallible; `gvr.resource`
/// may name a subresource (`pods/exec`).
///
/// # Errors
/// The review request failed or came back without a status.
pub async fn review_access(
    client: &Client,
    verb: &str,
    gvr: &Gvr,
    namespace: Option<&str>,
) -> Result<SubjectAccessReviewStatus> {
    let api: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    let review = review_for(verb, gvr, namespace);
    api.create(&PostParams::default(), &review)
        .await?
        .status
        .ok_or_else(|| {
            Error::Connect(kube::Error::Service(
                "the access review returned no status".into(),
            ))
        })
}

/// Answers "can I `verb` `gvr` in `namespace`?" and caches the answers.
///
/// Entries expire after the TTL (default 5 min). Call
/// [`invalidate_all`](Self::invalidate_all) on a context switch or after any `403`.
pub struct AccessCache {
    client: Client,
    ttl: Mutex<Duration>,
    entries: Mutex<HashMap<AccessKey, (bool, Instant)>>,
}

impl AccessCache {
    /// Default TTL: 5 minutes.
    pub const DEFAULT_TTL: Duration = Duration::from_mins(5);

    /// Create a cache with [`DEFAULT_TTL`](Self::DEFAULT_TTL).
    pub fn new(client: Client) -> Self {
        Self::with_ttl(client, Self::DEFAULT_TTL)
    }

    /// Create a cache with a custom TTL.
    pub fn with_ttl(client: Client, ttl: Duration) -> Self {
        Self {
            client,
            ttl: Mutex::new(ttl),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Whether the current user may `verb` `gvr` (in `namespace`, `None` =
    /// cluster-wide). If the review itself fails (network, review API forbidden),
    /// this **fails open** and returns `true` without caching: the API server
    /// remains the authority and the UI should not hide actions on a hiccup.
    pub async fn can_i(&self, verb: &str, gvr: &Gvr, namespace: Option<&str>) -> bool {
        let key = AccessKey {
            verb: verb.to_owned(),
            gvr: gvr.clone(),
            namespace: namespace.map(str::to_owned),
        };
        if let Some((allowed, at)) = self.lock().get(&key).copied()
            && at.elapsed() < self.ttl()
        {
            return allowed;
        }
        match review_access(&self.client, verb, gvr, namespace).await {
            Ok(status) => {
                self.lock().insert(key, (status.allowed, Instant::now()));
                status.allowed
            }
            Err(e) => {
                tracing::warn!(error = %e, verb, %gvr, "access review failed; assuming allowed");
                true
            }
        }
    }

    fn ttl(&self) -> Duration {
        *self.ttl.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn shorten_ttl(&self, ttl: Duration) {
        let mut current = self.ttl.lock().unwrap_or_else(PoisonError::into_inner);
        *current = ttl.min(*current);
    }

    /// Forget every cached answer.
    pub fn invalidate_all(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<AccessKey, (bool, Instant)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The kinds that decide what a user may do.
const RBAC_KINDS: [&str; 4] = [
    "roles",
    "rolebindings",
    "clusterroles",
    "clusterrolebindings",
];

/// Changes are gathered for this long before answers are dropped.
const SETTLE: Duration = Duration::from_millis(500);

/// How stale an answer may get when RBAC objects cannot be watched.
pub const UNWATCHED_TTL: Duration = Duration::from_mins(1);

/// Tells when cached access answers were dropped. See [`watch_permissions`];
/// dropping it stops the watches.
pub struct PermissionWatcher {
    changed: watch::Receiver<u64>,
    task: JoinHandle<()>,
}

impl PermissionWatcher {
    /// Wait until permissions may have changed. Returns `false` when nothing
    /// will be reported any more. Cancel safe.
    pub async fn changed(&mut self) -> bool {
        self.changed.changed().await.is_ok()
    }
}

impl Drop for PermissionWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Keep `cache` honest: watch the metadata of Roles, `ClusterRole`s and their
/// bindings, and drop every answer when one changes. Where a user may not watch
/// them, answers instead expire after `unwatched` and a change is reported that
/// often. Must run inside a tokio runtime.
pub fn watch_permissions(
    reflectors: &ReflectorManager,
    cache: Arc<AccessCache>,
    unwatched: Duration,
) -> PermissionWatcher {
    let sources = RBAC_KINDS.iter().enumerate().map(|(i, kind)| {
        let gvr = Gvr::new("rbac.authorization.k8s.io", "v1", *kind);
        let sub = reflectors.subscribe_metadata(&gvr, &Scope::AllNamespaces);
        events(sub).map(move |e| (i, e)).boxed()
    });
    let mut events = stream::select_all(sources);
    let (tx, changed) = watch::channel(0u64);
    let reflectors = reflectors.clone();
    let task = tokio::spawn(async move {
        let mut listed = [false; RBAC_KINDS.len()];
        let mut polling = false;
        // When to report: `SETTLE` after a change, or the next poll.
        let mut due: Option<tokio::time::Instant> = None;
        loop {
            let report = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                Some((kind, event)) = events.next() => {
                    let dirty = match event {
                        // A second list is a relist: something may have been missed.
                        WatchEvent::InitDone => std::mem::replace(&mut listed[kind], true),
                        WatchEvent::Apply(_) | WatchEvent::Delete(_) => listed[kind],
                        WatchEvent::Status(ConnState::Forbidden(_)) => {
                            polling = true;
                            cache.shorten_ttl(unwatched);
                            due.get_or_insert(tokio::time::Instant::now() + unwatched);
                            false
                        }
                        _ => false,
                    };
                    if dirty {
                        let soon = tokio::time::Instant::now() + SETTLE;
                        due = Some(due.map_or(soon, |at| at.min(soon)));
                    }
                }
                () = report => {
                    due = polling.then(|| tokio::time::Instant::now() + unwatched);
                    cache.invalidate_all();
                    // Cluster-wide lists refused before may be allowed now.
                    reflectors.forget_forbidden();
                    tx.send_modify(|n| *n += 1);
                }
            }
        }
    });
    PermissionWatcher { changed, task }
}

fn events(sub: SharedSubscription) -> futures::stream::BoxStream<'static, WatchEvent> {
    stream::unfold(
        sub,
        |mut s| async move { s.rx.recv().await.map(|e| (e, s)) },
    )
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subresources_are_split_for_the_review() {
        let gvr = Gvr::pods().with_resource("pods/exec");
        let attrs = review_for("create", &gvr, Some("ns"))
            .spec
            .resource_attributes
            .unwrap();
        assert_eq!(attrs.resource.as_deref(), Some("pods"));
        assert_eq!(attrs.subresource.as_deref(), Some("exec"));
        assert_eq!(attrs.verb.as_deref(), Some("create"));
        assert_eq!(attrs.namespace.as_deref(), Some("ns"));
        assert_eq!(attrs.group.as_deref(), Some(""));
        assert_eq!(attrs.version.as_deref(), Some("v1"));
    }

    #[test]
    fn plain_resources_have_no_subresource() {
        let attrs = review_for("list", &Gvr::pods(), None)
            .spec
            .resource_attributes
            .unwrap();
        assert_eq!(attrs.resource.as_deref(), Some("pods"));
        assert_eq!(attrs.subresource, None);
        assert_eq!(
            split_subresource("deployments/scale"),
            ("deployments", Some("scale"))
        );
    }
}
