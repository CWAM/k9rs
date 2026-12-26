//! `:create [kind]` / `ctrl-n` (a template in `$EDITOR`) and `:apply <file>`
//! (k9s asks #2001 / #969), over `k9rs_kube::ops::create`. Also the entry
//! point of the workflow commands (`:cp` is in [`crate::cp`]).

use std::sync::Arc;

use k9rs_core::Gvr;
use k9rs_kube::ops::OpError;
use k9rs_kube::ops::create::{KindTarget, apply_manifest, skeleton, template};
use k9rs_kube::{AccessCache, Discovery};
use kube::Client;

use crate::actions::{Io, Runtime, ViewCtx};
use crate::cp;
use crate::drafts::Draft;
use crate::editor::{confirm_draft, run_editor, strip_banner, with_banner};

/// What the controller knows when a workflow command is typed.
pub struct CmdEnv {
    /// API client.
    pub client: Client,
    /// Served kinds.
    pub discovery: Arc<Discovery>,
    /// RBAC cache.
    pub access: Arc<AccessCache>,
    /// `--readonly`.
    pub read_only: bool,
    /// The active namespace (the context's default when showing all).
    pub namespace: String,
    /// The kind of the table on screen, if it is a resource table.
    pub current: Option<Gvr>,
    /// The kubeconfig context (drafts are kept per context).
    pub context: String,
}

/// Run `:create`, `:apply` or `:cp` in the background.
pub fn command(env: CmdEnv, rt: Runtime, io: Io, verb: &str, args: &str) {
    if !io.writable(env.read_only, &format!(":{verb}")) {
        return;
    }
    let args = args.trim().to_owned();
    match verb {
        "create" => {
            let gvr = if args.is_empty() {
                env.current.clone()
            } else {
                env.discovery.resolve(&args)
            };
            let Some(gvr) = gvr else {
                return io.error(if args.is_empty() {
                    "usage: :create <kind>".to_owned()
                } else {
                    format!("unknown kind {args:?}")
                });
            };
            io.hold_keys();
            tokio::spawn(async move {
                create(&env, &rt, &io, &gvr).await;
                io.idle();
            });
        }
        "apply" => {
            if args.is_empty() {
                return io.error("usage: :apply <file>");
            }
            tokio::spawn(async move { apply_file(&env, &io, &args).await });
        }
        _ => {
            let transfer = match cp::parse_args(&args) {
                Ok(t) => t,
                Err(usage) => return io.error(usage),
            };
            io.hold_keys();
            let env = cp::CopyEnv {
                client: env.client,
                access: env.access,
                read_only: env.read_only,
                namespace: env.namespace,
            };
            tokio::spawn(async move {
                cp::run(&env, &io, transfer).await;
                io.idle();
            });
        }
    }
}

fn resolver(discovery: &Discovery) -> impl Fn(&str, &str) -> Option<KindTarget> + '_ {
    |api_version, kind| {
        discovery
            .iter()
            .find(|(g, i)| i.kind == kind && g.api_version() == api_version)
            .map(|(g, i)| KindTarget {
                gvr: g.clone(),
                namespaced: i.namespaced,
            })
    }
}

async fn apply_file(env: &CmdEnv, io: &Io, path: &str) {
    // Quotes are only needed to keep surrounding spaces.
    let path = path.trim_matches(['\'', '"']);
    let text = match tokio::fs::read_to_string(cp::home_path(path)).await {
        Ok(t) => t,
        Err(e) => return io.error(format!("{path}: {e}")),
    };
    // The context may have been switched while reading.
    if io.stale() || !io.writable(env.read_only, ":apply") {
        return;
    }
    let resolve = resolver(&env.discovery);
    match apply_manifest(&env.client, &text, &env.namespace, resolve).await {
        Ok(done) => io.status(done.join("; ")),
        Err(e) => io.error(format!("{path}: {e}")),
    }
}

/// `ctrl-n` in a resource table: create an object of the table's kind.
pub async fn from_table(ctx: &ViewCtx, rt: &Runtime, io: &Io) {
    if !io.writable(ctx.read_only, "create") {
        return;
    }
    let env = CmdEnv {
        client: ctx.client.clone(),
        discovery: ctx.discovery.clone(),
        access: ctx.access.clone(),
        read_only: ctx.read_only,
        namespace: ctx
            .scope_ns
            .clone()
            .unwrap_or_else(|| ctx.client.default_namespace().to_owned()),
        current: Some(ctx.gvr.clone()),
        context: ctx.cluster.context.clone().unwrap_or_default(),
    };
    create(&env, rt, io, &ctx.gvr).await;
}

/// Edit a template of `gvr` and apply it, reopening the editor on rejection.
/// Text that did not create anything is kept as a draft.
async fn create(env: &CmdEnv, rt: &Runtime, io: &Io, gvr: &Gvr) {
    let Some(info) = env.discovery.get(gvr) else {
        return io.error(format!("the cluster does not serve {}", gvr.resource));
    };
    let ns = info.namespaced.then_some(env.namespace.as_str());
    if !env.access.can_i("create", gvr, ns).await {
        return io.error(format!("not allowed: you cannot create {}", gvr.resource));
    }
    let api_version = gvr.api_version();
    let original = template(&api_version, &info.kind, &env.namespace)
        .unwrap_or_else(|| skeleton(&api_version, &info.kind, ns));
    let slot = rt.drafts.slot(&[
        &env.context,
        "create",
        &gvr.to_string(),
        ns.unwrap_or_default(),
    ]);
    let Some(draft) = slot.offer(io, &format!("a new {}", info.kind)).await else {
        return io.status("create cancelled; the draft is kept");
    };
    let mut reopened = draft.is_some();
    let mut kept = draft;
    let mut working = match &kept {
        Some(d) => d.text.clone(),
        None => format!(
            "# Save to create the {}; quit unchanged to cancel.\n{original}",
            info.kind
        ),
    };
    let mut last: Option<String> = None;
    let (failed, message) = loop {
        if io.stale() {
            break (false, "create cancelled".to_owned());
        }
        // The editor takes the keyboard.
        io.idle();
        let edited = match run_editor(rt, &working).await {
            Ok(e) => e,
            Err(e) => break (true, e),
        };
        let stripped = strip_banner(&edited.text);
        let text = stripped.trim();
        let unchanged_draft = reopened && text == strip_banner(&working).trim();
        if !text.is_empty() && text != original.trim() {
            kept = Some(Draft {
                text: stripped.clone(),
                base: None,
            });
        }
        if !edited.ok {
            break (
                true,
                "the editor exited with an error; nothing created".into(),
            );
        }
        if text.is_empty() || text == original.trim() || last.as_deref() == Some(text) {
            break (false, "create cancelled".into());
        }
        if unchanged_draft && !confirm_draft(io, "Create").await {
            break (false, "create cancelled".into());
        }
        reopened = false;
        if io.stale() {
            break (false, "create cancelled".into());
        }
        if !io.writable(env.read_only, "create") {
            break (false, "create cancelled".into());
        }
        let resolve = resolver(&env.discovery);
        match apply_manifest(&env.client, &stripped, &env.namespace, resolve).await {
            Ok(done) => {
                slot.remove();
                return io.status(done.join("; "));
            }
            Err(e @ (OpError::Invalid(_) | OpError::NotFound(_) | OpError::FieldConflicts(_))) => {
                last = Some(text.to_owned());
                working = with_banner(&e.to_string(), &stripped);
            }
            Err(e) => break (true, e.to_string()),
        }
    };
    let message = slot.keep(message, kept.as_ref());
    if failed {
        io.error(message);
    } else {
        io.status(message);
    }
}
