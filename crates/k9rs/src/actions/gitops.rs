//! Flux CD and Argo CD actions (ADR-0012): reconcile, suspend and resume,
//! refresh, sync, auto-sync off and on. Each is one patch of the object
//! ([`k9rs_kube::ops::gitops`]); no CLI and no Argo CD API server.
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>, src/app/mod.rs
//! and src/app/actions.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026
//! Nikola Milojević: which Flux and Argo CD actions a cluster UI offers, on
//! which kinds. Written anew for k9rs.

use k9rs_kube::OpError;
use k9rs_kube::ops::{self, gitops};
use k9rs_resources::actions::ActionDef;
use k9rs_resources::funcs::{argocd_appset_paused, argocd_auto_sync, flux_suspended};
use k9rs_tui::{ConfirmDialog, FieldKind, FieldSpec, InputDialog, TypeNameDialog};
use serde_json::Value;

use super::targets::{Group, result_label};
use super::{Io, Target, ViewCtx};

/// Reconcile, force reconcile, refresh or hard refresh every target: a request
/// the controller takes when it gets to it, so no dialog.
pub(super) async fn bulk(io: &Io, def: &ActionDef, groups: &[Group<'_>], skipped: &[String]) {
    if !io.writable(groups.iter().any(|(c, _)| c.read_only), def.label) {
        return;
    }
    let mut results = Vec::new();
    for (ctx, ts) in groups {
        for t in ts {
            let (client, gvr, ns) = (&ctx.client, &ctx.gvr, t.ns.as_deref());
            let r = match def.id {
                "reconcile" => ops::flux_reconcile(client, gvr, ns, &t.name, false).await,
                "force_reconcile" => ops::flux_reconcile(client, gvr, ns, &t.name, true).await,
                "refresh" => ops::argocd_refresh(client, gvr, ns, &t.name, false).await,
                _ => ops::argocd_refresh(client, gvr, ns, &t.name, true).await,
            };
            results.push((result_label(groups, ctx, t), r));
        }
    }
    // Rows of kinds without the action (a mixed view) count as not done.
    for line in skipped {
        let why = format!("{} is not offered there", def.label.to_lowercase());
        results.push((line.clone(), Err(OpError::Unsupported(why))));
    }
    io.report_many(&results);
}

/// The whole object of `t`, or `None` after saying why not.
async fn read(ctx: &ViewCtx, io: &Io, t: &Target) -> Option<Value> {
    match ctx.object(t.ns.as_deref(), &t.name).await {
        Ok(o) => Some((*o).clone()),
        Err(e) => {
            io.error(e);
            None
        }
    }
}

/// Suspend a Flux object, or resume a suspended one: `s`, as on a `CronJob`.
pub(super) async fn flux_suspend(ctx: &ViewCtx, io: &Io, t: &Target) {
    let Some(obj) = read(ctx, io, t).await else {
        return;
    };
    let suspend = !flux_suspended(&obj);
    if !io.writable(ctx.read_only, "suspend") {
        return;
    }
    let r = ops::flux_suspend(&ctx.client, &ctx.gvr, t.ns.as_deref(), &t.name, suspend).await;
    io.report(&r);
}

/// What the sync dialog says about `app`: where it syncs from, with which
/// options.
fn sync_lines(app: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_owned();
    if let Some(sources) = app.pointer("/spec/sources").and_then(Value::as_array) {
        lines.push(format!("{} sources", sources.len()));
        for s in sources.iter().take(4) {
            lines.push(format!("  {}", text(s.get("repoURL"))));
        }
    } else if let Some(s) = app.pointer("/spec/source") {
        let at = [s.get("targetRevision"), s.get("path").or(s.get("chart"))]
            .into_iter()
            .map(text)
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>();
        let at = if at.is_empty() {
            String::new()
        } else {
            format!(" ({})", at.join(", "))
        };
        lines.push(format!("source: {}{at}", text(s.get("repoURL"))));
    }
    let options = app
        .pointer("/spec/syncPolicy/syncOptions")
        .and_then(Value::as_array)
        .map(|o| {
            o.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    if !options.is_empty() {
        lines.push(format!("options: {options}"));
    }
    lines.push("Prune deletes what is no longer in Git.".to_owned());
    lines
}

/// The dialog that asks whether to sync `label`, and whether to prune.
fn sync_dialog(label: &str, app: &Value) -> InputDialog {
    InputDialog::new(
        format!("Sync application {label}"),
        vec![FieldSpec::new("prune", "Prune", FieldKind::Bool).default_value("false")],
    )
    .with_lines(sync_lines(app))
    .destructive("Sync")
}

/// Sync an Argo CD Application now; with prune, only once its name is typed.
pub(super) async fn sync(ctx: &ViewCtx, io: &Io, t: &Target) {
    let Some(app) = read(ctx, io, t).await else {
        return;
    };
    if gitops::operation_in_flight(&app) {
        io.error(format!(
            "sync {}: {}",
            t.label(),
            gitops::OPERATION_IN_PROGRESS
        ));
        return;
    }
    let Some(v) = io.ask(sync_dialog(&t.label(), &app)).await else {
        return;
    };
    let prune = v.field("prune") == Some("true");
    if prune {
        let d = TypeNameDialog::new(
            format!("Sync {} with prune", t.label()),
            vec!["Resources that are no longer in Git will be deleted.".to_owned()],
            t.name.clone(),
        );
        if io.ask(d).await.is_none() {
            return;
        }
    }
    if !io.writable(ctx.read_only, "sync") {
        return;
    }
    let ns = t.ns.as_deref();
    let r = ops::argocd_sync(&ctx.client, &ctx.gvr, ns, &t.name, &app, prune).await;
    io.report(&r);
}

/// What turning auto-sync of `obj` off or on will do, and which way it goes.
fn autosync_plan(appset: bool, obj: &Value) -> (bool, String) {
    let stash = |key: &str| {
        obj.pointer("/metadata/annotations")
            .and_then(|a| a.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    if appset {
        if argocd_appset_paused(obj) {
            let back = match stash(gitops::APPLICATIONS_SYNC_STASH).as_deref() {
                None | Some("null") => {
                    "Applications will be synced again as the policy allows.".to_owned()
                }
                Some(s) => format!("applicationsSync goes back to {s}."),
            };
            return (true, back);
        }
        let what = "Applications will be created, but no longer changed or deleted \
                    (applicationsSync: create-only).";
        return (false, what.to_owned());
    }
    if argocd_auto_sync(obj) {
        return (
            false,
            "Argo CD will sync only when asked; the automated policy is kept.".to_owned(),
        );
    }
    let back = match stash(gitops::AUTOMATED_STASH) {
        Some(s) => format!("The automated policy comes back: {s}"),
        None => "No saved policy: enabled with defaults (automated: {}).".to_owned(),
    };
    (true, back)
}

/// Turn automated sync of an Application off or on; pause or resume an
/// `ApplicationSet`.
pub(super) async fn autosync(ctx: &ViewCtx, io: &Io, t: &Target) {
    let Some(obj) = read(ctx, io, t).await else {
        return;
    };
    let appset = ctx.gvr.resource == "applicationsets";
    let (enable, what) = autosync_plan(appset, &obj);
    let kind = if appset {
        "applicationset"
    } else {
        "application"
    };
    let title = format!(
        "Auto-sync {} for {kind} {}",
        if enable { "on" } else { "off" },
        t.label()
    );
    if io
        .ask(ConfirmDialog::new(title, vec![what]))
        .await
        .is_none()
    {
        return;
    }
    if !io.writable(ctx.read_only, "auto-sync") {
        return;
    }
    let ns = t.ns.as_deref();
    let r = ops::argocd_autosync(&ctx.client, &ctx.gvr, ns, &t.name, &obj, enable).await;
    io.report(&r);
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_tui::Dialog;
    use serde_json::json;

    fn guestbook() -> Value {
        json!({
            "metadata": {"name": "guestbook", "namespace": "argocd"},
            "spec": {
                "source": {"repoURL": "https://git.example.com/apps",
                    "targetRevision": "HEAD", "path": "guestbook"},
                "syncPolicy": {"automated": {"prune": true},
                    "syncOptions": ["CreateNamespace=true", "ServerSideApply=true"]},
            },
        })
    }

    #[test]
    fn sync_dialog_snapshot() {
        let mut d = sync_dialog("argocd/guestbook", &guestbook());
        let shot = k9rs_testkit::render_to_string(64, 14, |f| d.draw(f, f.area()));
        k9rs_testkit::insta::assert_snapshot!(shot);
    }

    #[test]
    fn autosync_says_which_way_it_goes() {
        let on = guestbook();
        let (enable, what) = autosync_plan(false, &on);
        assert!(!enable && what.contains("kept"), "{what}");
        let off = json!({"metadata": {"annotations":
            {gitops::AUTOMATED_STASH: r#"{"prune":true}"#}}});
        let (enable, what) = autosync_plan(false, &off);
        assert!(enable && what.contains(r#"{"prune":true}"#), "{what}");
        let (enable, what) = autosync_plan(false, &json!({}));
        assert!(enable && what.contains("automated: {}"), "{what}");
        let (enable, what) = autosync_plan(true, &json!({}));
        assert!(!enable && what.contains("create-only"), "{what}");
        let paused = json!({"metadata": {"annotations":
            {gitops::APPLICATIONS_SYNC_STASH: "\"create-update\""}},
            "spec": {"syncPolicy": {"applicationsSync": "create-only"}}});
        let (enable, what) = autosync_plan(true, &paused);
        assert!(enable && what.contains("create-update"), "{what}");
    }
}
