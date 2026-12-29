//! Scale.

use k9rs_kube::ops;
use k9rs_tui::{FieldKind, FieldSpec, InputDialog};
use serde_json::Value;

use super::{Io, Target, ViewCtx};

fn replicas_of(obj: &Value) -> i64 {
    obj.pointer("/spec/replicas")
        .and_then(Value::as_i64)
        .unwrap_or(1)
}

pub(super) async fn scale(ctx: &ViewCtx, io: &Io, t: &Target) {
    let obj = match ctx.object(t.ns.as_deref(), &t.name).await {
        Ok(o) => o,
        Err(e) => return io.error(e),
    };
    let form = InputDialog::new(
        format!(
            "Scale {} {}",
            ctx.gvr.resource.trim_end_matches('s'),
            t.label()
        ),
        vec![
            FieldSpec::new("replicas", "Replicas", FieldKind::Integer { min: Some(0) })
                .default_value(replicas_of(&obj).to_string())
                .required(),
        ],
    );
    let Some(v) = io.ask(form).await else { return };
    let Some(n) = v.field("replicas").and_then(|s| s.parse::<i32>().ok()) else {
        return io.error("replicas must be a whole number");
    };
    if !io.writable(ctx.read_only, "scale") {
        return;
    }
    let r = ops::scale(&ctx.client, &ctx.gvr, t.ns.as_deref(), &t.name, n).await;
    io.report(&r);
}
