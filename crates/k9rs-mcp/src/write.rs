//! Mutating tools. Each needs `confirm: true`, passes an RBAC pre-check and is
//! audited before and after it runs.

use k9rs_core::Gvr;
use k9rs_kube::{OpError, OpOutcome, ops};
use k9rs_resources::high_blast_radius;
use serde::Deserialize;

use crate::cluster::{Cluster, Kind, check_name};
use crate::error::ToolError;
use crate::server::McpServer;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScaleArgs {
    kind: String,
    name: String,
    namespace: Option<String>,
    replicas: i32,
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TargetArgs {
    kind: String,
    name: String,
    namespace: Option<String>,
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteArgs {
    kind: String,
    name: String,
    namespace: Option<String>,
    confirm_name: Option<String>,
    uid: Option<String>,
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CordonArgs {
    node: String,
    #[serde(default)]
    uncordon: bool,
    #[serde(default)]
    confirm: bool,
}

/// The gates of every write that need no cluster. The configuration is read
/// again each time: it may have been locked since the server started.
fn confirmed(s: &McpServer, confirm: bool) -> Result<(), ToolError> {
    if let Some(why) = s.configured_read_only() {
        return Err(ToolError::Forbidden(format!("read-only: {why}")));
    }
    if confirm {
        Ok(())
    } else {
        Err(ToolError::Invalid(
            "this changes the cluster: repeat the call with confirm=true once the user agrees"
                .into(),
        ))
    }
}

/// Resolve a target; namespaced kinds need an explicit namespace.
async fn target<'a>(
    cluster: &Cluster,
    kind: &str,
    name: &str,
    namespace: Option<&'a str>,
) -> Result<(Kind, Option<&'a str>), ToolError> {
    let kind = cluster.resolve(kind).await?;
    check_name("name", name)?;
    if !kind.info.namespaced {
        return Ok((kind, None));
    }
    let ns = namespace.ok_or_else(|| {
        ToolError::Invalid("namespace is required for changes to namespaced objects".into())
    })?;
    check_name("namespace", ns)?;
    Ok((kind, Some(ns)))
}

async fn allowed(
    cluster: &Cluster,
    verb: &str,
    gvr: &Gvr,
    namespace: Option<&str>,
) -> Result<(), ToolError> {
    if cluster.access.can_i(verb, gvr, namespace).await {
        Ok(())
    } else {
        Err(ToolError::Forbidden(format!(
            "RBAC does not allow you to {verb} {}",
            gvr.resource
        )))
    }
}

/// Run `op`, writing what was asked and how it ended to the audit sink.
async fn audited(
    s: &McpServer,
    what: String,
    op: impl Future<Output = Result<OpOutcome, OpError>>,
) -> Result<String, ToolError> {
    let context = s
        .opts
        .context
        .as_deref()
        .or_else(|| s.kubeconfigs.current_context())
        .unwrap_or("-");
    let what = format!("context={context} {what}");
    (s.opts.audit)(&format!("requested {what}"));
    match op.await {
        Ok(out) => {
            (s.opts.audit)(&format!("succeeded {what}"));
            let mut text = out.message;
            for w in out.warnings {
                text.push_str("\nwarning: ");
                text.push_str(&w);
            }
            Ok(text)
        }
        Err(e) => {
            (s.opts.audit)(&format!("failed {what}: {e}"));
            Err(e.into())
        }
    }
}

pub(crate) async fn scale(s: &McpServer, a: ScaleArgs) -> Result<String, ToolError> {
    confirmed(s, a.confirm)?;
    let c = s.cluster().await?;
    let (kind, ns) = target(c, &a.kind, &a.name, a.namespace.as_deref()).await?;
    let sub = kind
        .gvr
        .with_resource(format!("{}/scale", kind.gvr.resource));
    allowed(c, "patch", &sub, ns).await?;
    let what = format!(
        "scale {} ns={} name={} replicas={}",
        kind.gvr,
        ns.unwrap_or("-"),
        a.name,
        a.replicas
    );
    let op = ops::scale(c.client(), &kind.gvr, ns, &a.name, a.replicas);
    audited(s, what, op).await
}

pub(crate) async fn restart(s: &McpServer, a: TargetArgs) -> Result<String, ToolError> {
    confirmed(s, a.confirm)?;
    let c = s.cluster().await?;
    let (kind, ns) = target(c, &a.kind, &a.name, a.namespace.as_deref()).await?;
    allowed(c, "patch", &kind.gvr, ns).await?;
    let what = format!(
        "restart {} ns={} name={}",
        kind.gvr,
        ns.unwrap_or("-"),
        a.name
    );
    let op = ops::restart(c.client(), &kind.gvr, ns, &a.name);
    audited(s, what, op).await
}

pub(crate) async fn delete(s: &McpServer, a: DeleteArgs) -> Result<String, ToolError> {
    confirmed(s, a.confirm)?;
    let c = s.cluster().await?;
    let (kind, ns) = target(c, &a.kind, &a.name, a.namespace.as_deref()).await?;
    if high_blast_radius(&kind.gvr) && a.confirm_name.as_deref() != Some(a.name.as_str()) {
        return Err(ToolError::Invalid(format!(
            "deleting a {} takes much with it: also pass confirm_name with the object's name, \
             once the user has named it",
            kind.gvr.resource.trim_end_matches('s')
        )));
    }
    allowed(c, "delete", &kind.gvr, ns).await?;
    let mut what = format!(
        "delete {} ns={} name={}",
        kind.gvr,
        ns.unwrap_or("-"),
        a.name
    );
    if let Some(uid) = &a.uid {
        what = format!("{what} uid={uid:?}");
    }
    let opts = ops::DeleteOpts {
        uid: a.uid,
        ..ops::DeleteOpts::default()
    };
    let op = ops::delete(c.client(), &kind.gvr, ns, &a.name, opts);
    audited(s, what, op).await
}

pub(crate) async fn cordon(s: &McpServer, a: CordonArgs) -> Result<String, ToolError> {
    confirmed(s, a.confirm)?;
    check_name("node", &a.node)?;
    let c = s.cluster().await?;
    allowed(c, "patch", &Gvr::nodes(), None).await?;
    let verb = if a.uncordon { "uncordon" } else { "cordon" };
    let what = format!("{verb} node={}", a.node);
    let op = async {
        if a.uncordon {
            ops::uncordon(c.client(), &a.node).await
        } else {
            ops::cordon(c.client(), &a.node).await
        }
    };
    audited(s, what, op).await
}
