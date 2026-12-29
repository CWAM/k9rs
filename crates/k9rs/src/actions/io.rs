//! The channels a flow talks through: dialogs, flash line and UI commands.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use k9rs_core::Action;
use k9rs_kube::ops::{OpOutcome, OpResult};
use k9rs_tui::{Dialog, DialogValue};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::msg::UiCmd;

// --------------------------------------------------------------------- io

type Waiting = HashMap<u64, oneshot::Sender<Option<DialogValue>>>;

/// Matches dialog answers (sent by the root) to the flows waiting for them.
#[derive(Default)]
pub struct DialogBroker {
    inner: Mutex<(u64, Waiting)>,
}

impl DialogBroker {
    fn register(&self) -> (u64, oneshot::Receiver<Option<DialogValue>>) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.0 += 1;
        let token = g.0;
        let (tx, rx) = oneshot::channel();
        g.1.insert(token, tx);
        (token, rx)
    }

    fn cancel_all(&self) {
        // Dropping the senders wakes the waiting flows with "cancelled".
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .clear();
    }

    /// Deliver the answer of dialog `token`. Unknown tokens are ignored.
    pub fn resolve(&self, token: u64, value: Option<DialogValue>) {
        let tx = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .remove(&token);
        if let Some(tx) = tx {
            let _ = tx.send(value);
        }
    }
}

/// Channels a flow talks through.
#[derive(Clone)]
pub struct Io {
    ui: UnboundedSender<UiCmd>,
    actions: UnboundedSender<Action>,
    broker: Arc<DialogBroker>,
    /// Session counter, bumped by [`Io::reset`].
    epoch: Arc<AtomicU64>,
    /// The session this `Io` belongs to.
    born: u64,
    /// The live read-only switch, shared by every flow.
    pub(super) gate: Arc<AtomicBool>,
    /// This flow has told the root to hold keys back ([`UiCmd::Busy`]).
    busy: Arc<AtomicBool>,
}

/// First line of `s`, with a count of the rest: the flash line is one line.
pub fn one_line(s: &str) -> String {
    let mut lines = s.lines();
    let first = lines.next().unwrap_or_default().to_owned();
    match lines.count() {
        0 => first,
        n => format!("{first} (+{n} more)"),
    }
}

impl Io {
    /// A new `Io`.
    pub fn new(ui: UnboundedSender<UiCmd>, actions: UnboundedSender<Action>) -> Self {
        Self {
            ui,
            actions,
            broker: Arc::default(),
            epoch: Arc::default(),
            born: 0,
            gate: Arc::default(),
            busy: Arc::default(),
        }
    }

    /// A handle for a new flow, tied to the current cluster session.
    pub(super) fn for_flow(&self) -> Self {
        Self {
            born: self.epoch.load(Ordering::SeqCst),
            busy: Arc::default(),
            ..self.clone()
        }
    }

    /// The cluster session changed: cancel open dialogs, and make flows started
    /// before now unable to get a confirmation (their client is the old one).
    pub fn reset(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.broker.cancel_all();
    }

    pub(crate) fn stale(&self) -> bool {
        self.born != self.epoch.load(Ordering::SeqCst)
    }

    /// The one read-only gate: every flow that changes the cluster asks it
    /// right before it does, after its last dialog. `read_only` is what the
    /// flow was started with; the live switch counts too. `false`, with the
    /// reason shown, when `what` may not run.
    pub fn writable(&self, read_only: bool, what: &str) -> bool {
        let locked = read_only || self.gate.load(Ordering::SeqCst);
        if locked {
            self.error(format!("read-only mode: {what} is disabled"));
        }
        !locked
    }

    /// Show `dialog` and wait for the answer; `None` when cancelled.
    pub async fn ask(&self, dialog: impl Dialog + 'static) -> Option<DialogValue> {
        if self.stale() {
            return None;
        }
        let (token, rx) = self.broker.register();
        // The dialog takes over the keyboard from here.
        self.busy.store(false, Ordering::SeqCst);
        let _ = self.ui.send(UiCmd::Dialog {
            token,
            dialog: Box::new(dialog),
        });
        let _ = self.actions.send(Action::Render);
        rx.await.ok().flatten().filter(|_| !self.stale())
    }

    /// Show a dialog that stays while a job runs. The receiver completes when
    /// the user dismisses it (or the session changes); [`Io::close`] takes it
    /// away. `None` when this flow is from an older session.
    pub(crate) fn watch(
        &self,
        dialog: impl Dialog + 'static,
    ) -> Option<(u64, oneshot::Receiver<Option<DialogValue>>)> {
        if self.stale() {
            return None;
        }
        let (token, rx) = self.broker.register();
        self.busy.store(false, Ordering::SeqCst);
        self.ui(UiCmd::Dialog {
            token,
            dialog: Box::new(dialog),
        });
        Some((token, rx))
    }

    /// Take a [`Io::watch`] dialog away.
    pub(crate) fn close(&self, token: u64) {
        self.broker.resolve(token, None);
        self.ui(UiCmd::CloseDialog(token));
    }

    /// Answer a dialog (called by the controller).
    pub fn answer(&self, token: u64, value: Option<DialogValue>) {
        self.broker.resolve(token, value);
    }

    /// Hold keys back until [`Io::idle`] or the next dialog.
    pub(crate) fn hold_keys(&self) {
        self.busy.store(true, Ordering::SeqCst);
        self.ui(UiCmd::Busy(true));
    }

    /// Release the keys, if this flow still holds them.
    pub fn idle(&self) {
        if self.busy.swap(false, Ordering::SeqCst) {
            self.ui(UiCmd::Busy(false));
        }
    }

    /// Informational flash.
    pub fn status(&self, s: impl AsRef<str>) {
        let _ = self.actions.send(Action::Status(one_line(s.as_ref())));
    }

    /// Error flash.
    pub fn error(&self, s: impl AsRef<str>) {
        let _ = self.actions.send(Action::Error(one_line(s.as_ref())));
    }

    /// Ask for a redraw.
    pub(crate) fn redraw(&self) {
        let _ = self.actions.send(Action::Render);
    }

    /// Send a UI command and ask for a redraw.
    pub fn ui(&self, c: UiCmd) {
        let _ = self.ui.send(c);
        let _ = self.actions.send(Action::Render);
    }

    /// Flash the result of an operation.
    pub fn report(&self, r: &OpResult) {
        match r {
            Ok(o) => self.status(outcome_text(o)),
            Err(e) => self.error(e.to_string()),
        }
    }

    /// Flash the results of one operation per target.
    pub fn report_many(&self, results: &[(String, OpResult)]) {
        if let [(_, r)] = results {
            return self.report(r);
        }
        let failed: Vec<String> = results
            .iter()
            .filter_map(|(t, r)| r.as_ref().err().map(|e| format!("{t}: {e}")))
            .collect();
        let ok = results.len() - failed.len();
        if failed.is_empty() {
            let first = results
                .iter()
                .find_map(|(_, r)| r.as_ref().ok())
                .map(outcome_text)
                .unwrap_or_default();
            self.status(format!("{ok}/{} done; {first}", results.len()));
        } else {
            self.error(format!(
                "{ok}/{} done; {}",
                results.len(),
                failed.join("; ")
            ));
        }
    }
}

fn outcome_text(o: &OpOutcome) -> String {
    if o.warnings.is_empty() {
        o.message.clone()
    } else {
        format!("{} (warning: {})", o.message, o.warnings.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_tui::ConfirmDialog;
    use tokio::sync::mpsc::unbounded_channel;

    #[tokio::test]
    async fn a_session_reset_cancels_dialogs_of_older_flows() {
        let (ui, mut ui_rx) = unbounded_channel();
        let (act, _act_rx) = unbounded_channel();
        let io = Io::new(ui, act);
        let flow = io.for_flow();
        let waiting = tokio::spawn({
            let flow = flow.clone();
            async move { flow.ask(ConfirmDialog::new("t", vec![])).await }
        });
        assert!(matches!(ui_rx.recv().await, Some(UiCmd::Dialog { .. })));
        io.reset();
        assert_eq!(waiting.await.ok(), Some(None));
        // A late question from the old flow is not even shown.
        assert_eq!(flow.ask(ConfirmDialog::new("t", vec![])).await, None);
        assert!(ui_rx.try_recv().is_err());
    }
}
