//! From a key press to the flow or plugin that answers it.

use k9rs_resources::actions::{ActionState, DisabledReason};
use k9rs_tui::Selection;

use super::bindings::{Bound, bindings, lookup, reaches};
use super::run::run_action;
use super::targets::is_multi;
use super::{Io, Runtime, ViewCtx};
use crate::keys::Press;
use crate::plugin_exec;

pub(super) async fn dispatch(ctx: &ViewCtx, rt: &Runtime, io: &Io, press: &Press, sel: &Selection) {
    let key = press.key;
    if crate::shell::on_key(ctx, rt, io, press, sel).await {
        return;
    }
    // The key was pressed with no row under the cursor (rows still on their
    // way, or filtered out): say so rather than ignore it.
    if sel.key.is_none()
        && let Some(what) = needs_row(ctx, rt, press).await
    {
        io.status(no_row(&what));
        return;
    }
    let Some(desc) = &ctx.action_descriptor() else {
        return;
    };
    let ns = ctx
        .pod
        .as_ref()
        .map(|(ns, _)| ns.as_str())
        .or(match &sel.key {
            Some(row) => row.namespace.as_deref(),
            None => ctx.scope_ns.as_deref(),
        });
    let acts = ctx.actions(desc, ns, ctx.read_only).await;
    let mut binds = bindings(ctx, rt, &acts);
    binds.retain(|(_, b)| reaches(press, b));
    // Marked rows of other kinds: the cursor's kind need not have the action.
    if lookup(&binds, key).is_none() && !sel.marked.is_empty() {
        for kind in ctx.peers.iter() {
            let row = sel
                .marked
                .iter()
                .find(|k| ctx.of_row(k).is_some_and(|c| c.gvr == kind.gvr));
            let (Some(row), Some(desc)) = (row, kind.action_descriptor()) else {
                continue;
            };
            let acts = kind
                .actions(&desc, row.namespace.as_deref(), kind.read_only)
                .await;
            let other = bindings(kind, rt, &acts);
            if let Some(Bound::Action(def, ActionState::Enabled)) = lookup(&other, key)
                && is_multi(def.id)
                && press.allows(def.id)
            {
                run_action(ctx, rt, io, def, sel).await;
                return;
            }
        }
    }
    match lookup(&binds, key) {
        // Needs no row: an empty table is where one creates.
        Some(Bound::Action(def, ActionState::Enabled)) if def.id == "create" => {
            io.hold_keys();
            crate::create::from_table(ctx, rt, io).await;
        }
        // Acts on the view's pods, whatever the cursor is on.
        Some(Bound::Action(def, ActionState::Enabled)) if def.id == "sanitize" => {
            io.hold_keys();
            crate::purge::run(ctx, io).await;
        }
        _ if sel.key.is_none() => {}
        Some(Bound::Plugin(name)) => {
            plugin_exec::run_plugin(ctx, rt, io, name, sel).await;
        }
        Some(Bound::Action(def, ActionState::Enabled)) => run_action(ctx, rt, io, def, sel).await,
        Some(Bound::Action(
            def,
            ActionState::Disabled(DisabledReason::Forbidden { verb, resource }),
        )) => {
            io.error(format!(
                "{} is not allowed: you cannot {verb} {resource}",
                def.label
            ));
        }
        None if ctx.read_only => {
            // Was it a mutating action? Ask the table again without read-only.
            let all = ctx.actions(desc, ns, false).await;
            let mut binds = bindings(ctx, rt, &all);
            binds.retain(|(_, b)| reaches(press, b));
            if let Some(Bound::Action(def, _)) = lookup(&binds, key)
                && def.mutating
            {
                io.error(format!("read-only mode: {} is disabled", def.label));
            }
        }
        None => {}
    }
}

/// The flash for a key that acts on a row, pressed when none is selected.
pub(crate) fn no_row(what: &str) -> String {
    format!("{what}: no row is selected, nothing done")
}

/// The name of the action or plugin `press` stands for, if it needs a row.
/// In a mixed view any of the kinds may be the one that has it: there is no row
/// to say which.
async fn needs_row(ctx: &ViewCtx, rt: &Runtime, press: &Press) -> Option<String> {
    for kind in ctx.kinds() {
        let Some(desc) = kind.action_descriptor() else {
            continue;
        };
        let ns = kind.scope_ns.as_deref();
        let acts = kind.actions(&desc, ns, kind.read_only).await;
        let mut binds = bindings(kind, rt, &acts);
        binds.retain(|(_, b)| reaches(press, b));
        match lookup(&binds, press.key) {
            Some(Bound::Action(def, _)) if !matches!(def.id, "create" | "sanitize") => {
                return Some(def.label.to_owned());
            }
            Some(Bound::Plugin(name)) => return Some(name.clone()),
            _ => {}
        }
    }
    None
}
