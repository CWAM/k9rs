//! Cached `SelfSubjectAccessReview` answers.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
};
use k9rs_core::Gvr;
use kube::Client;
use kube::api::{Api, PostParams};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AccessKey {
    verb: String,
    gvr: Gvr,
    namespace: Option<String>,
}

/// Answers "can I `verb` `gvr` in `namespace`?" and caches the answers.
///
/// Entries expire after the TTL (default 5 min). Call
/// [`invalidate_all`](Self::invalidate_all) on a context switch or after any `403`.
pub struct AccessCache {
    client: Client,
    ttl: Duration,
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
            ttl,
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
            && at.elapsed() < self.ttl
        {
            return allowed;
        }
        let review = SelfSubjectAccessReview {
            spec: SelfSubjectAccessReviewSpec {
                resource_attributes: Some(ResourceAttributes {
                    verb: Some(verb.to_owned()),
                    group: Some(gvr.group.clone()),
                    version: Some(gvr.version.clone()),
                    resource: Some(gvr.resource.clone()),
                    namespace: namespace.map(str::to_owned),
                    ..ResourceAttributes::default()
                }),
                non_resource_attributes: None,
            },
            ..SelfSubjectAccessReview::default()
        };
        let api: Api<SelfSubjectAccessReview> = Api::all(self.client.clone());
        match api.create(&PostParams::default(), &review).await {
            Ok(resp) => {
                let allowed = resp.status.is_some_and(|s| s.allowed);
                self.lock().insert(key, (allowed, Instant::now()));
                allowed
            }
            Err(e) => {
                tracing::warn!(error = %e, verb, %gvr, "access review failed; assuming allowed");
                true
            }
        }
    }

    /// Forget every cached answer.
    pub fn invalidate_all(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<AccessKey, (bool, Instant)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
