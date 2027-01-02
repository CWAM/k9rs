//! Mutating operations against the API server (ADR-0004).
//!
//! Every operation is a small `async fn` taking a [`kube::Client`] and a
//! target (`Gvr`, namespace, name) and returning an [`OpOutcome`] with a
//! user-facing message, or an [`OpError`] whose `Display` is fit for a status
//! bar. Nothing here knows about the UI; *which* operations are offered for a
//! kind lives in `k9rs_resources::actions`.
//!
//! | Module | Operations |
//! |---|---|
//! | [`delete()`] | `delete`, `kill` |
//! | [`workload`] | `scale`, `restart`, `set_image`, `undo_deployment`, `rollback_replicaset` |
//! | [`cronjob`] | `cronjob_trigger`, `cronjob_suspend` |
//! | [`gitops`] | `flux_reconcile`, `flux_suspend`, `argocd_refresh`, `argocd_sync`, `argocd_autosync` (ADR-0012) |
//! | [`node`] | `cordon`, `uncordon`, `drain` |
//! | [`apply`] | `apply_yaml` (server-side apply) |
//! | [`edit`] | `edit_prepare`, `edit_save` (merge patch) |
//! | [`create`] | templates, multi-document `apply_manifest` |
//! | [`debug`] | ephemeral debug containers |
//! | [`copy`] | files to and from containers (tar over exec) |

#![expect(
    clippy::doc_markdown,
    clippy::similar_names,
    reason = "module docs name Kubernetes terms in plain prose; parallel op names read alike"
)]

pub mod apply;
pub mod copy;
pub mod create;
pub mod cronjob;
pub mod debug;
pub mod delete;
pub mod edit;
pub mod gitops;
pub mod node;
pub mod workload;

use std::fmt::Write as _;

use k9rs_core::{Gvr, Scope};
use kube::Client;
use kube::api::{Api, DynamicObject};
use kube::core::Status;

pub use apply::{ApplyOpts, apply_yaml};
pub use cronjob::{cronjob_suspend, cronjob_trigger};
pub use delete::{DeleteOpts, Propagation, delete, kill};
pub use edit::{EDIT_MANAGER, edit_patch, edit_prepare, edit_save};
pub use gitops::{argocd_autosync, argocd_refresh, argocd_sync, flux_reconcile, flux_suspend};
pub use node::{DrainEvent, DrainOpts, cordon, drain, uncordon};
pub use workload::{restart, rollback_replicaset, scale, set_image, undo_deployment};

/// Result alias for operations.
pub type OpResult = Result<OpOutcome, OpError>;

/// What a successful operation reports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpOutcome {
    /// One-line, user-facing success message.
    pub message: String,
    /// Non-fatal caveats the UI should surface (e.g. "force delete").
    pub warnings: Vec<String>,
}

impl OpOutcome {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            warnings: Vec::new(),
        }
    }

    pub(crate) fn warn(mut self, warning: impl Into<String>) -> Self {
        self.warnings.push(warning.into());
        self
    }
}

/// One field that another field manager owns, reported by a server-side-apply
/// conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldConflict {
    /// Field path, e.g. `.spec.replicas`.
    pub field: String,
    /// The manager that owns it, e.g. `kubectl-client-side-apply`.
    pub manager: String,
}

/// Why an operation failed.
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    /// RBAC refused the request (HTTP 403).
    #[error("forbidden: {0}")]
    Forbidden(String),
    /// The target does not exist (HTTP 404).
    #[error("not found: {0}")]
    NotFound(String),
    /// Server-side apply found fields owned by other managers.
    #[error("{}", fmt_conflicts(.0))]
    FieldConflicts(Vec<FieldConflict>),
    /// The object changed since it was read (HTTP 409, optimistic concurrency).
    #[error("the object was modified meanwhile: {0}")]
    Stale(String),
    /// The input or the server rejected the request as invalid (400/422).
    #[error("invalid: {0}")]
    Invalid(String),
    /// The operation does not apply to this kind of resource.
    #[error("{0}")]
    Unsupported(String),
    /// The target is not in a state where the operation makes sense.
    #[error("{0}")]
    Precondition(String),
    /// A drain was refused before touching any pod; one entry per pod.
    #[error("cannot drain: {}", .0.join("; "))]
    DrainBlocked(Vec<String>),
    /// A drain ran but some pods were not evicted; one entry per pod.
    #[error("drain incomplete: {}", .0.join("; "))]
    DrainIncomplete(Vec<String>),
    /// A drain was cancelled by the user. Accepted evictions stay.
    #[error("{}", fmt_cancelled(*.cordoned, .evicted, .pending))]
    DrainCancelled {
        /// The node had already been cordoned (it stays so).
        cordoned: bool,
        /// Pods (`namespace/name`) whose eviction the server had accepted.
        evicted: Vec<String>,
        /// Pods that were not evicted.
        pending: Vec<String>,
    },
    /// A wait exceeded its deadline.
    #[error("{what} timed out after {after:?}")]
    Timeout {
        /// What was being waited for.
        what: String,
        /// The deadline that elapsed.
        after: std::time::Duration,
    },
    /// Any other API or transport failure.
    #[error("{0}")]
    Api(String),
}

fn fmt_cancelled(cordoned: bool, evicted: &[String], pending: &[String]) -> String {
    let list = |v: &[String]| match v {
        [] => String::new(),
        _ => format!(" ({})", v.join(", ")),
    };
    let node = if cordoned {
        "the node stays cordoned"
    } else {
        "the node was not changed"
    };
    format!(
        "drain cancelled: {} pod(s) evicted{}; {} not evicted{}; {node}",
        evicted.len(),
        list(evicted),
        pending.len(),
        list(pending),
    )
}

fn fmt_conflicts(conflicts: &[FieldConflict]) -> String {
    let mut out = format!(
        "server-side apply conflict: {} field(s) owned by other managers",
        conflicts.len()
    );
    for c in conflicts {
        let _ = write!(out, "\n  {} (managed by {})", c.field, c.manager);
    }
    out
}

impl OpError {
    /// Classify a `kube::Error`. `what` names the target for messages.
    pub(crate) fn from_kube(err: kube::Error, what: &str) -> Self {
        match err {
            kube::Error::Api(status) => Self::from_status(&status, what),
            other => Self::Api(format!("{what}: {other}")),
        }
    }

    pub(crate) fn from_status(status: &Status, what: &str) -> Self {
        match status.code {
            403 => Self::Forbidden(format!("{what}: {}", status.message)),
            404 => Self::NotFound(format!("{what}: {}", status.message)),
            400 | 422 => Self::Invalid(format!("{what}: {}", status.message)),
            409 => {
                let conflicts = parse_conflicts(status);
                if conflicts.is_empty() {
                    Self::Stale(status.message.clone())
                } else {
                    Self::FieldConflicts(conflicts)
                }
            }
            _ => Self::Api(format!("{what}: {}", status.message)),
        }
    }

    /// `true` for HTTP 429 (eviction blocked by a `PodDisruptionBudget`).
    pub(crate) fn is_too_many_requests(err: &kube::Error) -> bool {
        matches!(err, kube::Error::Api(s) if s.code == 429)
    }
}

/// Extract `FieldManagerConflict` causes from a 409 `Status`.
fn parse_conflicts(status: &Status) -> Vec<FieldConflict> {
    let causes = status.details.as_ref().map_or(&[][..], |d| &d.causes[..]);
    causes
        .iter()
        .filter(|c| c.reason == "FieldManagerConflict")
        .map(|c| FieldConflict {
            field: c.field.clone(),
            manager: manager_of(&c.message),
        })
        .collect()
}

/// `conflict with "kubectl" using apps/v1: .spec.replicas` → `kubectl`.
fn manager_of(message: &str) -> String {
    message
        .split('"')
        .nth(1)
        .map_or_else(|| "unknown".to_owned(), str::to_owned)
}

/// A dynamic API handle: namespaced when `ns` is given, otherwise cluster-wide.
pub(crate) fn api_for(client: &Client, gvr: &Gvr, ns: Option<&str>) -> Api<DynamicObject> {
    let scope = ns.map_or(Scope::Cluster, |n| Scope::Namespace(n.to_owned()));
    crate::util::dynamic_api(client.clone(), gvr, &scope)
}

/// `ns/name` or `name`, for messages.
pub(crate) fn display_target(gvr: &Gvr, ns: Option<&str>, name: &str) -> String {
    match ns {
        Some(ns) if !ns.is_empty() => format!("{} {ns}/{name}", gvr.resource),
        _ => format!("{} {name}", gvr.resource),
    }
}

/// URL path of one object, for the few calls that bypass [`Api`].
pub(crate) fn object_path(gvr: &Gvr, ns: Option<&str>, name: &str) -> String {
    let mut p = if gvr.is_core() {
        format!("/api/{}", gvr.version)
    } else {
        format!("/apis/{}/{}", gvr.group, gvr.version)
    };
    if let Some(ns) = ns.filter(|n| !n.is_empty()) {
        let _ = write!(p, "/namespaces/{ns}");
    }
    let _ = write!(p, "/{}/{name}", gvr.resource);
    p
}

/// Random lower-case alphanumeric suffix in the Kubernetes `GenerateName`
/// alphabet (no vowels, no easily confused digits). Not cryptographic.
pub(crate) fn rand_suffix(len: usize) -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    const ALPHABET: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    let mut state = hasher.finish();
    (0..len)
        .map(|_| {
            // xorshift64*: plenty for a name suffix.
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let n = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
            let idx = (n >> 33) as usize % ALPHABET.len();
            char::from(ALPHABET[idx])
        })
        .collect()
}
