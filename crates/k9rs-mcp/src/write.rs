//! Mutating tools. Each passes an RBAC pre-check, is approved by the user (see
//! [`crate::approve`]; `confirm: true` where the client cannot ask) and is
//! audited before and after it runs.
//!
//! A tool only plans its change here. Nothing touches the cluster until the
//! server has the approval and calls [`run`].

use std::pin::Pin;

use k9rs_core::{Gvr, escape_untrusted};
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

/// A checked change, waiting for approval.
pub(crate) struct Planned<'a> {
    /// The audit line: context, verb and target.
    pub(crate) what: String,
    /// What the user is asked to approve.
    pub(crate) prompt: String,
    op: Pin<Box<dyn Future<Output = Result<OpOutcome, OpError>> + Send + 'a>>,
}

impl<'a> Planned<'a> {
    fn new(
        s: &McpServer,
        what: &str,
        action: &str,
        target: &str,
        op: impl Future<Output = Result<OpOutcome, OpError>> + Send + 'a,
    ) -> Self {
        let context = s.context_name().unwrap_or("-");
        let prompt = format!(
            "Allow this change to the cluster?\nAction: {action}\nContext: {context}\n{target}"
        );
        Self {
            what: format!("context={context} {what}"),
            prompt: escape_untrusted(&prompt).into_owned(),
            op: Box::pin(op),
        }
    }
}

/// k9rs's own `readOnly`. The configuration is read again each time: it may
/// have been locked since the server started, or while the user was asked.
pub(crate) fn writable(s: &McpServer) -> Result<(), ToolError> {
    match s.configured_read_only() {
        Some(why) => Err(ToolError::Forbidden(format!("read-only: {why}"))),
        None => Ok(()),
    }
}

/// The gates of every write that need no cluster. `asks`: the user will be
/// asked through the client, so the model's `confirm` does not matter.
fn confirmed(s: &McpServer, asks: bool, confirm: bool) -> Result<(), ToolError> {
    writable(s)?;
    if asks {
        Ok(())
    } else if s.opts.require_elicitation {
        Err(ToolError::Forbidden(
            "this server only changes the cluster after asking the user (--require-elicitation), \
             and this client does not support MCP elicitation; nothing changed"
                .into(),
        ))
    } else if confirm {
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

/// `kind`, `namespace/name`, as shown to the user.
fn object(kind: &Gvr, namespace: Option<&str>, name: &str) -> String {
    match namespace {
        Some(ns) => format!("Kind: {kind}\nObject: {ns}/{name}"),
        None => format!("Kind: {kind}\nObject: {name}"),
    }
}

/// Make an approved change, writing what was asked and how it ended to the
/// audit sink.
pub(crate) async fn run(s: &McpServer, planned: Planned<'_>) -> Result<String, ToolError> {
    let Planned { what, op, .. } = planned;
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

pub(crate) async fn scale(
    s: &McpServer,
    a: ScaleArgs,
    asks: bool,
) -> Result<Planned<'_>, ToolError> {
    confirmed(s, asks, a.confirm)?;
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
    let shown = format!(
        "{}\nReplicas: {}",
        object(&kind.gvr, ns, &a.name),
        a.replicas
    );
    let ns = ns.map(str::to_owned);
    let op =
        async move { ops::scale(c.client(), &kind.gvr, ns.as_deref(), &a.name, a.replicas).await };
    Ok(Planned::new(s, &what, "scale", &shown, op))
}

pub(crate) async fn restart(
    s: &McpServer,
    a: TargetArgs,
    asks: bool,
) -> Result<Planned<'_>, ToolError> {
    confirmed(s, asks, a.confirm)?;
    let c = s.cluster().await?;
    let (kind, ns) = target(c, &a.kind, &a.name, a.namespace.as_deref()).await?;
    allowed(c, "patch", &kind.gvr, ns).await?;
    let what = format!(
        "restart {} ns={} name={}",
        kind.gvr,
        ns.unwrap_or("-"),
        a.name
    );
    let shown = object(&kind.gvr, ns, &a.name);
    let ns = ns.map(str::to_owned);
    let op = async move { ops::restart(c.client(), &kind.gvr, ns.as_deref(), &a.name).await };
    Ok(Planned::new(s, &what, "restart", &shown, op))
}

pub(crate) async fn delete(
    s: &McpServer,
    a: DeleteArgs,
    asks: bool,
) -> Result<Planned<'_>, ToolError> {
    confirmed(s, asks, a.confirm)?;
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
    let shown = object(&kind.gvr, ns, &a.name);
    let ns = ns.map(str::to_owned);
    let op = async move {
        let opts = ops::DeleteOpts {
            uid: a.uid,
            ..ops::DeleteOpts::default()
        };
        ops::delete(c.client(), &kind.gvr, ns.as_deref(), &a.name, opts).await
    };
    Ok(Planned::new(s, &what, "delete", &shown, op))
}

pub(crate) async fn cordon(
    s: &McpServer,
    a: CordonArgs,
    asks: bool,
) -> Result<Planned<'_>, ToolError> {
    confirmed(s, asks, a.confirm)?;
    check_name("node", &a.node)?;
    let c = s.cluster().await?;
    allowed(c, "patch", &Gvr::nodes(), None).await?;
    let verb = if a.uncordon { "uncordon" } else { "cordon" };
    let what = format!("{verb} node={}", a.node);
    let shown = object(&Gvr::nodes(), None, &a.node);
    let op = async move {
        if a.uncordon {
            ops::uncordon(c.client(), &a.node).await
        } else {
            ops::cordon(c.client(), &a.node).await
        }
    };
    Ok(Planned::new(s, &what, verb, &shown, op))
}
