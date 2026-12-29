//! Handing the terminal to a child process.

use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;

// --------------------------------------------------------------- suspending

/// Runs blocking work that needs the real terminal (editor, shell, plugin).
pub trait Suspend: Send + Sync {
    /// Run `job` with the TUI suspended; completes when it has run.
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()>;
}

/// Suspends through the event loop ([`k9rs_tui::app::Suspender`]).
pub struct TuiSuspend(pub k9rs_tui::app::Suspender);

impl Suspend for TuiSuspend {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()> {
        let s = self.0.clone();
        // Ctrl-C now reaches k9rs as a signal too; it is meant for the child.
        let guard = crate::signals::hold_interrupt();
        Box::pin(async move {
            let _ = s.run(job).await;
            drop(guard);
        })
    }
}

/// Runs the job right away without touching a terminal (tests, headless).
pub struct InlineSuspend;

impl Suspend for InlineSuspend {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()> {
        job();
        Box::pin(std::future::ready(()))
    }
}

/// Run `f` with the terminal suspended and return its result.
pub async fn suspended<R: Send + 'static>(
    s: &dyn Suspend,
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    let slot = Arc::new(Mutex::new(None));
    let put = Arc::clone(&slot);
    s.run(Box::new(move || {
        *put.lock().unwrap_or_else(PoisonError::into_inner) = Some(f());
    }))
    .await;
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}
