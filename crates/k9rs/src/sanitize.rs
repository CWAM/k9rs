//! `z` on pods, k9s' *sanitize*: delete every completed or failed pod of the
//! view (`dao/pod.go` `Sanitize`).
//!
//! Unlike k9s, which asks for a fixed phrase and names nothing, the
//! confirmation lists the pods with their status and takes what every
//! multi-row delete takes (`delete N`), and the pods get their own grace
//! period, not 0.
//!
//! The pods are those the view holds: its namespaces and, after a drill-down,
//! its selector. The `/` filter and hidden completed pods do not narrow it.

use std::sync::{Arc, PoisonError};

use k9rs_core::json::str_at;
use k9rs_kube::ops::{self, DeleteOpts};
use k9rs_resources::sanitizable_status;
use k9rs_tui::TypeNameDialog;

use crate::actions::{Io, ViewCtx};

/// Pods named in the confirmation before the list is cut.
const LISTED: usize = 12;

/// One pod to delete.
struct Doomed {
    ns: String,
    name: String,
    uid: String,
    status: String,
}

/// The pods of the view to delete, by namespace and name.
fn doomed(ctx: &ViewCtx) -> Vec<Doomed> {
    // Unpacking takes a while: not under the lock the watch writes through.
    let pods: Vec<_> = ctx
        .store
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .map(Arc::clone)
        .collect();
    let mut out: Vec<Doomed> = pods
        .iter()
        .filter_map(|p| {
            let pod = p.value();
            Some(Doomed {
                status: sanitizable_status(&pod)?,
                ns: str_at(&pod, "/metadata/namespace")?.to_owned(),
                name: str_at(&pod, "/metadata/name")?.to_owned(),
                uid: str_at(&pod, "/metadata/uid").unwrap_or_default().to_owned(),
            })
        })
        .collect();
    out.sort_by(|a, b| (&a.ns, &a.name).cmp(&(&b.ns, &b.name)));
    out
}

/// Is `pod` still the object that was listed, and still to be deleted? It may
/// have recovered, or been replaced under the same name, while the dialog was
/// up.
fn still_doomed(ctx: &ViewCtx, pod: &Doomed) -> bool {
    let key = (Some(pod.ns.clone()), pod.name.clone());
    let found = ctx
        .store
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned();
    found.is_some_and(|p| {
        let v = p.value();
        str_at(&v, "/metadata/uid").unwrap_or_default() == pod.uid
            && sanitizable_status(&v).is_some()
    })
}

/// Confirm, then delete.
pub(crate) async fn run(ctx: &ViewCtx, io: &Io) {
    if !io.writable(ctx.read_only, "sanitize") {
        return;
    }
    let pods = doomed(ctx);
    let at = ctx
        .scope_ns
        .as_ref()
        .map_or_else(|| "this view".to_owned(), |ns| format!("namespace {ns}"));
    if pods.is_empty() {
        io.status(format!("sanitize: no completed or failed pods in {at}"));
        return;
    }
    let count = pods.len();
    let mut lines = vec![format!(
        "Delete {count} completed or failed pod(s) of {at}:"
    )];
    lines.extend(
        pods.iter()
            .take(LISTED)
            .map(|p| format!("  {}/{}  {}", p.ns, p.name, p.status)),
    );
    if count > LISTED {
        lines.push(format!("  … and {} more", count - LISTED));
    }
    let expected = match &pods[..] {
        [p] => p.name.clone(),
        _ => format!("delete {count}"),
    };
    let dialog = TypeNameDialog::new("Sanitize", lines, expected);
    if io.ask(dialog).await.is_none() || !io.writable(ctx.read_only, "sanitize") {
        return;
    }
    let mut deleted = 0;
    let mut failed = Vec::new();
    let mut changed = 0;
    for p in &pods {
        if !still_doomed(ctx, p) {
            changed += 1;
            continue;
        }
        let opts = DeleteOpts {
            uid: Some(p.uid.clone()).filter(|u| !u.is_empty()),
            ..DeleteOpts::default()
        };
        match ops::delete(&ctx.client, &ctx.gvr, Some(&p.ns), &p.name, opts).await {
            Ok(_) => deleted += 1,
            Err(e) => failed.push(format!("{}/{}: {e}", p.ns, p.name)),
        }
    }
    let mut done = format!("sanitized {deleted}/{count} pods");
    if changed > 0 {
        done.push_str(&format!("; {changed} changed meanwhile and were left"));
    }
    if failed.is_empty() {
        io.status(done);
    } else {
        io.error(format!("{done}; {}", failed.join("; ")));
    }
}
