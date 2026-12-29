//! Drain a node.

use std::time::Duration;

use k9rs_kube::ops;
use k9rs_kube::ops::{DrainEvent, DrainOpts};
use k9rs_tui::{FieldKind, FieldSpec, InputDialog, ProgressDialog, ProgressLines, TypeNameDialog};
use kube::Client;
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;

use super::{Io, Target, ViewCtx};

/// One-line progress text of a drain.
pub fn drain_progress(ev: &DrainEvent) -> String {
    match ev {
        DrainEvent::Cordoned => "drain: node cordoned".into(),
        DrainEvent::Planned { evict, skipped } => {
            format!("drain: evicting {evict} pod(s), skipping {skipped}")
        }
        DrainEvent::Skipped { pod, reason } => format!("drain: skipped {pod} ({reason})"),
        DrainEvent::Evicting(p) => format!("drain: evicting {p}"),
        DrainEvent::Retrying(p) => {
            format!("drain: {p} is protected by a PodDisruptionBudget; retrying")
        }
        DrainEvent::Evicted(p) => format!("drain: waiting for {p} to terminate"),
        DrainEvent::Gone(p) => format!("drain: {p} is gone"),
        DrainEvent::Failed { pod, error } => format!("drain: {pod} failed: {error}"),
        DrainEvent::Done => "drain: done".into(),
    }
}

pub(super) async fn drain(ctx: &ViewCtx, io: &Io, t: &Target) {
    let form = InputDialog::new(
        format!("Drain node {}", t.name),
        vec![
            FieldSpec::new("ignore_daemonsets", "Ignore DaemonSets", FieldKind::Bool)
                .default_value("true"),
            FieldSpec::new(
                "delete_emptydir_data",
                "Delete emptyDir data",
                FieldKind::Bool,
            ),
            FieldSpec::new("force", "Force (unmanaged pods)", FieldKind::Bool),
            FieldSpec::new(
                "grace",
                "Grace period (s, blank = pod's)",
                FieldKind::Integer { min: Some(0) },
            ),
            FieldSpec::new(
                "timeout",
                "Timeout (s)",
                FieldKind::Integer { min: Some(1) },
            )
            .default_value("300")
            .required(),
        ],
    );
    let Some(v) = io.ask(form).await else { return };
    let opts = DrainOpts {
        ignore_daemonsets: v.field("ignore_daemonsets") == Some("true"),
        delete_emptydir_data: v.field("delete_emptydir_data") == Some("true"),
        force: v.field("force") == Some("true"),
        grace_period: v.field("grace").and_then(|s| s.parse().ok()),
        timeout: v
            .field("timeout")
            .and_then(|s| s.parse().ok())
            .map(Duration::from_secs),
        ..DrainOpts::default()
    };
    let d = TypeNameDialog::new(
        "Drain node",
        vec![format!("Evict every pod from node {}.", t.name)],
        t.name.clone(),
    );
    if io.ask(d).await.is_none() || !io.writable(ctx.read_only, "drain") {
        return;
    }
    run_drain(&ctx.client, io, &t.name, &opts).await;
}

/// Counts of a running drain, as its progress dialog shows them.
#[derive(Default)]
struct DrainStatus {
    planned: usize,
    evicted: usize,
    gone: usize,
    failed: usize,
    last: String,
}

impl DrainStatus {
    fn record(&mut self, ev: &DrainEvent) {
        match ev {
            DrainEvent::Planned { evict, .. } => self.planned = *evict,
            DrainEvent::Evicted(_) => self.evicted += 1,
            DrainEvent::Gone(_) => self.gone += 1,
            DrainEvent::Failed { .. } => self.failed += 1,
            _ => {}
        }
        self.last = drain_progress(ev);
    }

    fn lines(&self, cancelling: bool) -> Vec<String> {
        vec![
            format!(
                "{} to evict · {} accepted · {} gone · {} failed",
                self.planned, self.evicted, self.gone, self.failed
            ),
            if cancelling {
                "cancelling…".to_owned()
            } else {
                self.last.clone()
            },
        ]
    }
}

/// Drain `node` behind a progress dialog whose Esc cancels.
async fn run_drain(client: &Client, io: &Io, node: &str, opts: &DrainOpts) {
    let lines = ProgressLines::default();
    let dialog = ProgressDialog::new(format!("Draining node {node}"), lines.clone());
    let Some((token, mut dismissed)) = io.watch(dialog) else {
        return;
    };
    let cancel = CancellationToken::new();
    let (tx, mut rx) = unbounded_channel::<DrainEvent>();
    let mut status = DrainStatus::default();
    let run = ops::drain(client, node, opts, &cancel, Some(&tx));
    tokio::pin!(run);
    let result = loop {
        lines.set(status.lines(cancel.is_cancelled()));
        io.redraw();
        tokio::select! {
            r = &mut run => break r,
            Some(ev) = rx.recv() => {
                status.record(&ev);
                if matches!(ev, DrainEvent::Failed { .. }) {
                    io.error(drain_progress(&ev));
                }
            }
            // Esc, or the session changed.
            _ = &mut dismissed, if !cancel.is_cancelled() => {
                cancel.cancel();
                io.status(format!("cancelling the drain of {node}…"));
            }
        }
    };
    io.close(token);
    io.report(&result);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::UiCmd;
    use k9rs_core::Action;

    #[tokio::test]
    async fn dismissing_the_progress_dialog_cancels_the_drain() {
        use k9rs_testkit::fake_api::{FakeServer, Reply, mock_client};
        let (client, handle) = mock_client();
        let _server = FakeServer::spawn(handle, |req| match req.path.as_str() {
            "/api/v1/pods" => Reply::list(
                vec![
                    serde_json::json!({"apiVersion": "v1", "kind": "Pod", "metadata": {
                    "name": "p", "namespace": "ns", "uid": "u",
                    "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet",
                        "name": "r", "uid": "r", "controller": true}]}}),
                ],
                "1",
            ),
            "/api/v1/nodes/n1" => Reply::ok(serde_json::json!(
                {"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1"}})),
            _ => Reply::status(429, "TooManyRequests", "disruption budget"),
        });
        let (ui, mut ui_rx) = unbounded_channel();
        let (act, mut act_rx) = unbounded_channel();
        let io = Io::new(ui, act);
        let opts = DrainOpts {
            timeout: None,
            retry_interval: Duration::from_millis(5),
            ..DrainOpts::default()
        };
        let flow = tokio::spawn({
            let io = io.for_flow();
            async move { run_drain(&client, &io, "n1", &opts).await }
        });
        let Some(UiCmd::Dialog { token, .. }) = ui_rx.recv().await else {
            panic!("no progress dialog");
        };
        io.answer(token, None);
        flow.await.expect("flow");
        assert!(
            std::iter::from_fn(|| ui_rx.try_recv().ok())
                .any(|c| matches!(c, UiCmd::CloseDialog(t) if t == token))
        );
        let report = std::iter::from_fn(|| act_rx.try_recv().ok())
            .filter_map(|a| match a {
                Action::Error(e) => Some(e),
                _ => None,
            })
            .last()
            .expect("report");
        assert!(
            report.contains("cancelled") && report.contains("ns/p"),
            "{report}"
        );
    }
}
