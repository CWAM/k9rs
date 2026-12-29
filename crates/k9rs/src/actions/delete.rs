//! Delete.

use k9rs_core::Gvr;
use k9rs_kube::ops;
use k9rs_kube::ops::{DeleteOpts, Propagation};
use k9rs_resources::high_blast_radius;
use k9rs_tui::{FieldKind, FieldSpec, InputDialog, TypeNameDialog};

use super::Io;
use super::targets::{Group, describe_groups, result_label};

/// Deletes that need something typed back: several objects at once, or one
/// that takes much with it.
fn needs_type_name(gvr: &Gvr, count: usize) -> bool {
    count > 1 || high_blast_radius(gvr)
}

fn parse_propagation(s: Option<&str>) -> Propagation {
    match s {
        Some("foreground") => Propagation::Foreground,
        Some("orphan") => Propagation::Orphan,
        _ => Propagation::Background,
    }
}

pub(super) async fn delete(io: &Io, groups: &[Group<'_>], skipped: &[String]) {
    let lines = describe_groups(groups);
    let count: usize = groups.iter().map(|(_, ts)| ts.len()).sum();
    let form = InputDialog::new(
        format!("Delete {}", lines[0]),
        vec![
            FieldSpec::new(
                "propagation",
                "Propagation",
                FieldKind::Dropdown(vec![
                    "background".into(),
                    "foreground".into(),
                    "orphan".into(),
                ]),
            )
            .default_value("background"),
            FieldSpec::new("force", "Force (grace period 0)", FieldKind::Bool),
        ],
    )
    .with_lines(lines[1..].iter().chain(skipped).cloned().collect())
    .destructive("Delete");
    let Some(v) = io.ask(form).await else { return };
    let opts = DeleteOpts {
        propagation: parse_propagation(v.field("propagation")),
        grace_period: None,
        force: v.field("force") == Some("true"),
        uid: None,
    };
    if groups
        .iter()
        .any(|(ctx, _)| needs_type_name(&ctx.gvr, count))
    {
        let expected = match groups.iter().flat_map(|(_, ts)| ts).collect::<Vec<_>>()[..] {
            [t] => t.name.clone(),
            _ => format!("delete {count}"),
        };
        let d = TypeNameDialog::new(
            format!("Confirm delete of {}", lines[0]),
            vec!["This cannot be undone.".to_owned()],
            expected,
        );
        if io.ask(d).await.is_none() {
            return;
        }
    }
    if !io.writable(groups.iter().any(|(c, _)| c.read_only), "delete") {
        return;
    }
    let mut results = Vec::new();
    for (ctx, ts) in groups {
        for t in ts {
            let opts = DeleteOpts {
                uid: t.uid.clone(),
                ..opts.clone()
            };
            let r = ops::delete(&ctx.client, &ctx.gvr, t.ns.as_deref(), &t.name, opts).await;
            results.push((result_label(groups, ctx, t), r));
        }
    }
    io.report_many(&results);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_name_rules() {
        assert!(needs_type_name(&Gvr::namespaces(), 1));
        assert!(needs_type_name(&Gvr::nodes(), 1));
        assert!(needs_type_name(&Gvr::pods(), 2));
        assert!(!needs_type_name(&Gvr::pods(), 1));
    }
}
