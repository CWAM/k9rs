//! Actions that only need a yes: kill, restart, trigger, cordon, uncordon.

use k9rs_kube::ops;
use k9rs_resources::actions::ActionDef;
use k9rs_tui::ConfirmDialog;

use super::Io;
use super::targets::{Group, describe_groups, result_label};

pub(super) async fn simple_confirm(
    io: &Io,
    def: &ActionDef,
    groups: &[Group<'_>],
    skipped: &[String],
    note: &str,
) {
    let mut lines = describe_groups(groups);
    lines.extend(skipped.iter().cloned());
    if !note.is_empty() {
        lines.push(note.to_owned());
    }
    let d = ConfirmDialog::new(def.label, lines);
    if io.ask(d).await.is_none() || !io.writable(groups.iter().any(|(c, _)| c.read_only), def.label)
    {
        return;
    }
    let mut results = Vec::new();
    for (ctx, ts) in groups {
        for t in ts {
            let ns = t.ns.as_deref();
            let r = match def.id {
                "kill" => {
                    let ns = ns.unwrap_or_default();
                    ops::kill(&ctx.client, ns, &t.name, t.uid.as_deref()).await
                }
                "restart" => ops::restart(&ctx.client, &ctx.gvr, ns, &t.name).await,
                "trigger" => {
                    ops::cronjob_trigger(&ctx.client, ns.unwrap_or_default(), &t.name).await
                }
                "cordon" => ops::cordon(&ctx.client, &t.name).await,
                _ => ops::uncordon(&ctx.client, &t.name).await,
            };
            results.push((result_label(groups, ctx, t), r));
        }
    }
    io.report_many(&results);
}
