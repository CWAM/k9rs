//! Footer hints of actions and plugins.

use k9rs_resources::actions::{ActionDef, ActionState};
use k9rs_tui::KeyHint;

use super::bindings::{kind_keys, scope_gvr};
use super::{Runtime, ViewCtx, single_key};

/// Actions that have a flow in this module.
const IMPLEMENTED: &[&str] = &[
    // Read-only views; the UI root routes their keys itself.
    "decode",
    "logs",
    "logs_previous",
    "delete",
    "kill",
    "sanitize",
    "scale",
    "restart",
    "set_image",
    "rollback",
    "trigger",
    "suspend",
    "reconcile",
    "force_reconcile",
    "refresh",
    "hard_refresh",
    "sync",
    "autosync",
    "cordon",
    "uncordon",
    "drain",
    "edit",
    "shell",
    "attach",
    "port_forward",
    "debug",
    "transfer",
    "create",
    "show_node",
    "show_forwards",
    "jump_owner",
    "replicasets",
    "sanitize",
    "used_by",
];

/// Footer hints of the plugins that bind in `ctx`.
pub(super) fn plugin_hints(ctx: &ViewCtx, rt: &Runtime) -> Vec<KeyHint> {
    let gvr = scope_gvr(ctx);
    let mut sc = ctx.scope_ctx();
    sc.gvr_string = &gvr;
    let shadowed = kind_keys(ctx, rt);
    rt.plugins
        .plugins_for(&sc, ctx.read_only)
        .into_iter()
        .filter(|e| {
            e.plugin.override_
                || single_key(e.shortcut.as_str()).is_none_or(|k| !shadowed.contains(&k))
        })
        .map(|e| {
            let desc = if e.plugin.description.is_empty() {
                e.name.clone()
            } else {
                e.plugin.description.clone()
            };
            KeyHint::new(e.shortcut.as_str().to_lowercase(), desc)
        })
        .collect()
}

/// Footer hints of the implemented actions; those RBAC refuses are greyed out,
/// and come last so that they are the first a narrow footer drops.
pub(super) fn action_hints(rt: &Runtime, acts: &[(ActionDef, ActionState)]) -> Vec<KeyHint> {
    let mut hints: Vec<KeyHint> = acts
        .iter()
        .filter(|(a, _)| IMPLEMENTED.contains(&a.id))
        .filter_map(|(a, s)| {
            let key = rt.keys.first(crate::keys::Scope::Table, a.id)?;
            let hint = KeyHint::new(key, a.label.to_lowercase());
            match s {
                ActionState::Enabled => Some(hint),
                ActionState::Disabled(_) => Some(hint.denied()),
            }
        })
        .collect();
    hints.sort_by_key(|h| h.denied);
    hints
}

/// Add the hints of `more` that `hints` lacks. One that any kind of a mixed
/// view allows is not greyed out.
pub(super) fn add_hints(hints: &mut Vec<KeyHint>, more: impl IntoIterator<Item = KeyHint>) {
    for hint in more {
        match hints
            .iter_mut()
            .find(|h| h.key == hint.key && h.desc == hint.desc)
        {
            Some(known) => known.denied &= hint.denied,
            None => hints.push(hint),
        }
    }
}
