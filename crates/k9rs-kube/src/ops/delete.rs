//! `delete` and `kill`.

use k9rs_core::Gvr;
use kube::Client;
use kube::api::{DeleteParams, Preconditions, PropagationPolicy};

use super::{OpError, OpOutcome, OpResult, api_for, display_target};

/// How dependents are garbage-collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Propagation {
    /// Delete the owner now, dependents in the background (API default for most kinds).
    #[default]
    Background,
    /// Dependents first, then the owner.
    Foreground,
    /// Leave dependents behind (they lose their owner reference).
    Orphan,
}

/// Options for [`delete`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeleteOpts {
    /// Dependent handling.
    pub propagation: Propagation,
    /// Seconds to wait for graceful termination; `None` = the object's default.
    pub grace_period: Option<i64>,
    /// Force deletion: grace period 0, overriding `grace_period`. A pod
    /// force-deleted may still be running on its node.
    pub force: bool,
    /// UID of the object the user chose. The server then refuses to delete
    /// another object that has taken its name since.
    pub uid: Option<String>,
}

/// Delete one object.
///
/// Options travel in the request body as `DeleteOptions` (what client-go and
/// kubectl send), not as query parameters.
///
/// With [`DeleteOpts::uid`] set, an object recreated under the same name is
/// left alone and the call fails with [`OpError::Precondition`].
pub async fn delete(
    client: &Client,
    gvr: &Gvr,
    ns: Option<&str>,
    name: &str,
    opts: DeleteOpts,
) -> OpResult {
    let target = display_target(gvr, ns, name);
    let grace = if opts.force {
        Some(0)
    } else {
        match opts.grace_period {
            Some(g) => Some(
                u32::try_from(g)
                    .map_err(|_| OpError::Invalid(format!("grace period must be >= 0, got {g}")))?,
            ),
            None => None,
        }
    };
    let dp = DeleteParams {
        grace_period_seconds: grace,
        propagation_policy: Some(match opts.propagation {
            Propagation::Background => PropagationPolicy::Background,
            Propagation::Foreground => PropagationPolicy::Foreground,
            Propagation::Orphan => PropagationPolicy::Orphan,
        }),
        preconditions: opts.uid.map(|uid| Preconditions {
            uid: Some(uid),
            resource_version: None,
        }),
        ..DeleteParams::default()
    };
    api_for(client, gvr, ns)
        .delete(name, &dp)
        .await
        .map_err(|e| match e {
            kube::Error::Api(s) if s.code == 409 && dp.preconditions.is_some() => {
                OpError::Precondition(format!(
                    "{target} changed since you selected it; nothing was deleted"
                ))
            }
            e => OpError::from_kube(e, &target),
        })?;
    let mut out = OpOutcome::new(format!("Deleted {target}"));
    if opts.force {
        out = out.warn(
            "force delete (grace period 0): the object is removed from the API immediately \
             but its workload may still be running on the node",
        );
    }
    Ok(out)
}

/// Kill a pod: delete with grace period 0 (k9s `ctrl-k`).
/// `uid` as in [`DeleteOpts::uid`].
pub async fn kill(client: &Client, ns: &str, pod: &str, uid: Option<&str>) -> OpResult {
    let mut out = delete(
        client,
        &Gvr::pods(),
        Some(ns),
        pod,
        DeleteOpts {
            grace_period: Some(0),
            uid: uid.map(str::to_owned),
            ..DeleteOpts::default()
        },
    )
    .await?;
    out.message = format!("Killed pod {ns}/{pod}");
    Ok(out)
}
