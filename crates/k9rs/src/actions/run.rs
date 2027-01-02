//! Starting the flow of an action; editing.

use k9rs_resources::actions::ActionDef;
use k9rs_tui::Selection;

use super::confirm::simple_confirm;
use super::delete::delete;
use super::drain::drain;
use super::gitops;
use super::image::set_image;
use super::rollout::{rollback, suspend};
use super::scale::scale;
use super::targets::{groups, is_multi, targets};
use super::{Io, Runtime, Target, ViewCtx};

/// Actions whose flow opens a dialog at once, which takes over the held keys.
/// Every other action releases them before it starts.
const DIALOG_FIRST: &[&str] = &[
    "delete",
    "kill",
    "restart",
    "trigger",
    "cordon",
    "uncordon",
    "scale",
    "set_image",
    "rollback",
    "sync",
    "autosync",
    "drain",
    "shell",
    "attach",
    "port_forward",
    "debug",
    "transfer",
];

pub(super) async fn run_action(
    ctx: &ViewCtx,
    rt: &Runtime,
    io: &Io,
    def: &ActionDef,
    sel: &Selection,
) {
    let multi = is_multi(def.id);
    if !DIALOG_FIRST.contains(&def.id) {
        io.idle();
    }
    if multi {
        let (groups, skipped) = groups(ctx, def, sel).await;
        if groups.iter().all(|(_, ts)| ts.is_empty()) {
            return;
        }
        return match def.id {
            "delete" => delete(io, &groups, &skipped).await,
            "kill" => simple_confirm(io, def, &groups, &skipped, "grace period 0").await,
            "reconcile" | "force_reconcile" | "refresh" | "hard_refresh" => {
                gitops::bulk(io, def, &groups, &skipped).await;
            }
            _ => simple_confirm(io, def, &groups, &skipped, "").await,
        };
    }
    let ts = targets(sel, false);
    let Some(first) = ts.first() else { return };
    match def.id {
        "scale" => scale(ctx, io, first).await,
        "set_image" => set_image(ctx, io, first).await,
        "rollback" => rollback(ctx, io, first).await,
        "suspend" => suspend(ctx, io, first).await,
        "sync" => gitops::sync(ctx, io, first).await,
        "autosync" => gitops::autosync(ctx, io, first).await,
        "drain" => drain(ctx, io, first).await,
        "shell" | "attach" | "port_forward" => {
            // In a container list the row names a container of `ctx.pod`.
            let (ns, pod, container) = match &ctx.pod {
                Some((ns, pod)) => (ns.as_str(), pod.as_str(), Some(first.name.as_str())),
                None => (
                    first.ns.as_deref().unwrap_or_default(),
                    first.name.as_str(),
                    None,
                ),
            };
            if def.id == "port_forward" {
                crate::pf::forward_object(ctx, io, &ctx.gvr, ns, pod, container).await;
                return;
            }
            let mode = if def.id == "shell" {
                crate::shell::Mode::Shell
            } else {
                crate::shell::Mode::Attach
            };
            let container = container.map(str::to_owned);
            crate::shell::open(ctx, rt, io, mode, ns, pod, container).await;
        }
        "debug" | "transfer" => {
            let (ns, pod, container) = match &ctx.pod {
                Some((ns, pod)) => (ns.as_str(), pod.as_str(), Some(first.name.as_str())),
                None => (
                    first.ns.as_deref().unwrap_or_default(),
                    first.name.as_str(),
                    None,
                ),
            };
            if def.id == "debug" {
                crate::debug::open(ctx, rt, io, ns, pod, container).await;
            } else {
                let env = crate::cp::CopyEnv {
                    client: ctx.client.clone(),
                    access: ctx.access.clone(),
                    read_only: ctx.read_only,
                    namespace: ns.to_owned(),
                };
                crate::cp::dialog(&env, io, ns, pod, container).await;
            }
        }
        "edit" => edit(ctx, rt, io, first).await,
        // Opened by the root as `CtlMsg::Select`; nothing to run here.
        "yaml" | "describe" | "decode" | "logs" | "logs_previous" => {}
        _ => io.status(format!("{} is not implemented yet", def.label)),
    }
}

async fn edit(ctx: &ViewCtx, rt: &Runtime, io: &Io, t: &Target) {
    if !io.writable(ctx.read_only, "edit") {
        return;
    }
    let ns = t.ns.as_deref();
    let obj = match ctx.object(ns, &t.name).await {
        Ok(o) => (*o).clone(),
        Err(e) => return io.error(e),
    };
    let slot = rt.drafts.slot(&[
        ctx.cluster.context.as_deref().unwrap_or_default(),
        "edit",
        &ctx.gvr.to_string(),
        ns.unwrap_or_default(),
        &t.name,
    ]);
    crate::editor::edit_object(&ctx.client, rt, io, &ctx.gvr, ns, obj, &slot).await;
}
