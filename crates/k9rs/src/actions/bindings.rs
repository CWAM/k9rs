//! Which action or plugin a key is bound to in a view.

use k9rs_core::{Gvr, Key, ObjectKey};
use k9rs_resources::actions::{ActionDef, ActionState, available_actions};
use k9rs_tui::keymap::normalize;

use super::{Runtime, ViewCtx, single_key};
use crate::keys::{Press, Scope};

/// What a key is bound to in a view.
#[derive(Debug, Clone)]
pub(super) enum Bound {
    Action(ActionDef, ActionState),
    Plugin(String),
}

/// The `gvr_string` plugin scopes match against.
/// A key taken over by an `override: true` plugin: on every row (`None`), or in
/// a mixed view on the rows of one kind.
pub type Override = (Option<String>, Key);

/// Does one of `overrides` take `key` on the row `selected` of the view `view`?
pub fn overridden(
    overrides: &[Override],
    view: &Gvr,
    selected: Option<&ObjectKey>,
    key: Key,
) -> bool {
    let kind = selected.and_then(|k| crate::multi::row_kind(view, k));
    overrides
        .iter()
        .any(|(of, k)| *k == key && of.as_deref().is_none_or(|of| kind == Some(of)))
}

pub(super) fn scope_gvr(ctx: &ViewCtx) -> String {
    if ctx.pod.is_some() {
        k9rs_resources::Registry::containers_gvr().to_string()
    } else {
        ctx.gvr.to_string()
    }
}

pub(super) fn bindings(
    ctx: &ViewCtx,
    rt: &Runtime,
    acts: &[(ActionDef, ActionState)],
) -> Vec<(Key, Bound)> {
    let gvr = scope_gvr(ctx);
    let mut sc = ctx.scope_ctx();
    sc.gvr_string = &gvr;
    let mut out: Vec<(Key, Bound)> = Vec::new();
    // Plugins first: `plugins_for` only returns the ones that may bind here
    // (non-overriding built-in clashes are already dropped).
    let shadowed = kind_keys(ctx, rt);
    for e in rt.plugins.plugins_for(&sc, ctx.read_only) {
        if let Some(k) = single_key(e.shortcut.as_str())
            && (e.plugin.override_ || !shadowed.contains(&k))
        {
            out.push((k, Bound::Plugin(e.name.clone())));
        }
    }
    for (def, state) in acts {
        for k in def.default_keys {
            if let Some(k) = single_key(k) {
                out.push((k, Bound::Action(*def, state.clone())));
            }
        }
    }
    out
}

/// The keys built in on this view's kind only (ADR-0012): a plugin on one of
/// them is shadowed here unless it overrides. Read-only mode and RBAC do not
/// free them, so that a key means the same on a kind whatever one may do.
pub(super) fn kind_keys(ctx: &ViewCtx, rt: &Runtime) -> Vec<Key> {
    let Some(desc) = ctx.action_descriptor() else {
        return Vec::new();
    };
    available_actions(&desc, None, false, |_, _, _| true)
        .iter()
        .filter(|(a, _)| a.local_keys)
        .flat_map(|(a, _)| rt.keys.held(Scope::Table, a.id))
        .collect()
}

/// May this press run `bound`?
pub(super) fn reaches(press: &Press, bound: &Bound) -> bool {
    match bound {
        Bound::Action(def, _) => press.allows(def.id),
        Bound::Plugin(_) => press.plugins,
    }
}

pub(super) fn lookup(binds: &[(Key, Bound)], key: Key) -> Option<&Bound> {
    let key = normalize(key);
    binds.iter().find(|(k, _)| *k == key).map(|(_, b)| b)
}
