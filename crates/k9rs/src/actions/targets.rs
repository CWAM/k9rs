//! The objects an action applies to, by marked rows and kind.

use std::sync::PoisonError;

use k9rs_core::json::str_at;
use k9rs_core::{Gvr, ObjectKey};
use k9rs_resources::actions::{ActionDef, ActionState};
use k9rs_tui::Selection;

use super::ViewCtx;

// -------------------------------------------------------------------- flows

/// One object an action applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Namespace (`None` for cluster-scoped kinds).
    pub ns: Option<String>,
    /// Name.
    pub name: String,
    /// UID of the object the row showed when the action was chosen; deletes
    /// are bound to it.
    pub uid: Option<String>,
}

impl Target {
    fn of(k: &ObjectKey) -> Self {
        Self {
            ns: k.namespace.clone(),
            name: k.name.clone(),
            uid: None,
        }
    }

    /// Note the UID of the object `ctx` holds under this name. Called before
    /// any dialog, during which the name may pass to another object.
    fn with_uid(mut self, ctx: &ViewCtx) -> Self {
        let found = ctx
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(self.ns.clone(), self.name.clone()))
            .cloned();
        self.uid = found.and_then(|o| str_at(&o.value(), "/metadata/uid").map(str::to_owned));
        self
    }

    pub(super) fn label(&self) -> String {
        match &self.ns {
            Some(ns) => format!("{ns}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

pub(super) fn targets(sel: &Selection, multi: bool) -> Vec<Target> {
    if multi && !sel.marked.is_empty() {
        return sel.marked.iter().map(Target::of).collect();
    }
    sel.key.iter().map(Target::of).collect()
}

fn describe_targets(gvr: &Gvr, ts: &[Target]) -> Vec<String> {
    let kind = gvr.resource.trim_end_matches('s');
    let mut lines = vec![match ts {
        [t] => format!("{kind} {}", t.label()),
        _ => format!("{} {}", ts.len(), gvr.resource),
    }];
    if ts.len() > 1 {
        lines.extend(ts.iter().take(6).map(|t| format!("  {}", t.label())));
        if ts.len() > 6 {
            lines.push(format!("  … and {} more", ts.len() - 6));
        }
    }
    lines
}

/// Actions that apply to every marked row.
pub(super) fn is_multi(id: &str) -> bool {
    matches!(
        id,
        "delete"
            | "kill"
            | "restart"
            | "cordon"
            | "uncordon"
            | "trigger"
            | "reconcile"
            | "force_reconcile"
            | "refresh"
            | "hard_refresh"
    )
}

/// The targets of one kind, with the context that acts on them.
pub(super) type Group<'a> = (&'a ViewCtx, Vec<Target>);

/// Sort the rows `def` applies to into groups of one kind each. In a mixed view
/// rows whose kind does not offer the action (or does not allow it) are left out
/// and named in the second value.
pub(super) async fn groups<'a>(
    ctx: &'a ViewCtx,
    def: &ActionDef,
    sel: &Selection,
) -> (Vec<Group<'a>>, Vec<String>) {
    if ctx.peers.is_empty() {
        let ts = targets(sel, true).into_iter().map(|t| t.with_uid(ctx));
        return (vec![(ctx, ts.collect())], Vec::new());
    }
    let keys: Vec<&ObjectKey> = if sel.marked.is_empty() {
        sel.key.iter().collect()
    } else {
        sel.marked.iter().collect()
    };
    let mut out: Vec<Group<'a>> = Vec::new();
    let mut skipped = Vec::new();
    for key in keys {
        let Some(kind) = ctx.of_row(key) else {
            continue;
        };
        let t = Target::of(key);
        // Asked per row; the answers are cached.
        let offered = match kind.action_descriptor() {
            Some(desc) => kind
                .actions(&desc, t.ns.as_deref(), kind.read_only)
                .await
                .iter()
                .any(|(a, s)| a.id == def.id && *s == ActionState::Enabled),
            None => false,
        };
        if !offered {
            let kind = kind.gvr.resource.trim_end_matches('s');
            skipped.push(format!("skipped (not possible): {kind} {}", t.label()));
            continue;
        }
        let t = t.with_uid(kind);
        match out.iter_mut().find(|(c, _)| c.gvr == kind.gvr) {
            Some((_, ts)) => ts.push(t),
            None => out.push((kind, vec![t])),
        }
    }
    (out, skipped)
}

/// The confirmation lines for `groups`: a headline, then the objects.
pub(super) fn describe_groups(groups: &[Group<'_>]) -> Vec<String> {
    if let [(ctx, ts)] = groups {
        return describe_targets(&ctx.gvr, ts);
    }
    let all: Vec<String> = groups
        .iter()
        .flat_map(|(ctx, ts)| {
            let kind = ctx.gvr.resource.trim_end_matches('s');
            ts.iter().map(move |t| format!("  {kind} {}", t.label()))
        })
        .collect();
    let mut lines = vec![format!("{} objects", all.len())];
    let more = all.len().saturating_sub(12);
    lines.extend(all.into_iter().take(12));
    if more > 0 {
        lines.push(format!("  … and {more} more"));
    }
    lines
}

/// What the result list calls a target.
pub(super) fn result_label(groups: &[Group<'_>], ctx: &ViewCtx, t: &Target) -> String {
    if groups.len() == 1 {
        return t.label();
    }
    format!("{} {}", ctx.gvr.resource.trim_end_matches('s'), t.label())
}
