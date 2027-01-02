//! Rollback and suspend (`CronJob`s here, Flux kinds in [`super::gitops`]).

use k9rs_kube::ops;
use k9rs_tui::{ConfirmDialog, FieldKind, FieldSpec, InputDialog};
use serde_json::Value;

use super::{Io, Target, ViewCtx};

pub(super) async fn rollback(ctx: &ViewCtx, io: &Io, t: &Target) {
    let ns = t.ns.clone().unwrap_or_default();
    let r = if ctx.gvr.resource == "deployments" {
        let form = InputDialog::new(
            format!("Roll back deployment {}", t.label()),
            vec![
                FieldSpec::new(
                    "revision",
                    "Revision (0 = previous)",
                    FieldKind::Integer { min: Some(0) },
                )
                .default_value("0")
                .required(),
            ],
        )
        .destructive("Roll back");
        let Some(v) = io.ask(form).await else { return };
        let rev = v
            .field("revision")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if !io.writable(ctx.read_only, "rollback") {
            return;
        }
        ops::undo_deployment(&ctx.client, &ns, &t.name, rev).await
    } else {
        let d = ConfirmDialog::new(
            "Rollback",
            vec![format!(
                "Roll the owning deployment back to the revision of replicaset {}?",
                t.label()
            )],
        );
        if io.ask(d).await.is_none() || !io.writable(ctx.read_only, "rollback") {
            return;
        }
        ops::rollback_replicaset(&ctx.client, &ns, &t.name).await
    };
    io.report(&r);
}

pub(super) async fn suspend(ctx: &ViewCtx, io: &Io, t: &Target) {
    if ops::gitops::flux_kind(&ctx.gvr) {
        return super::gitops::flux_suspend(ctx, io, t).await;
    }
    let obj = match ctx.object(t.ns.as_deref(), &t.name).await {
        Ok(o) => o,
        Err(e) => return io.error(e),
    };
    let now = obj
        .pointer("/spec/suspend")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !io.writable(ctx.read_only, "suspend") {
        return;
    }
    let r = ops::cronjob_suspend(
        &ctx.client,
        t.ns.as_deref().unwrap_or_default(),
        &t.name,
        !now,
    )
    .await;
    io.report(&r);
}
