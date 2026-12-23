//! Process signals, handled in one place.
//!
//! Nothing is installed until something here is first used; from then on a
//! signal still ends k9rs (terminal restored, exit status `128 + n`), except:
//!
//! * while an [`InterruptGuard`] lives, `SIGINT` (ctrl-c on a terminal in
//!   cooked mode) is left to the child in the foreground, so ctrl-c at a
//!   credential prompt ends the credential plugin and not k9rs;
//! * pods registered with [`delete_on_exit`] are deleted before leaving.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k9rs_kube::exec::{NodeShell, delete_node_shell};
use kube::Client;

/// How long leaving waits for the pods to be deleted.
const CLEANUP: Duration = Duration::from_secs(5);

const INTERRUPT: i32 = 2;

#[derive(Default)]
struct State {
    listening: bool,
    holds: usize,
    interrupted: bool,
    next: u64,
    pods: Vec<(u64, Client, NodeShell)>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `f` on the state, installing the handlers the first time. Needs a tokio
/// runtime.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut guard = state();
    let s = guard.get_or_insert_with(State::default);
    if !s.listening {
        s.listening = true;
        listen();
    }
    f(s)
}

/// See [`hold_interrupt`].
#[derive(Debug)]
pub struct InterruptGuard(());

impl InterruptGuard {
    /// Was `SIGINT` received while held?
    pub fn interrupted(&self) -> bool {
        state().as_ref().is_some_and(|s| s.interrupted)
    }
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        with(|s| s.holds = s.holds.saturating_sub(1));
    }
}

/// Keep `SIGINT` from ending k9rs while the guard lives.
pub fn hold_interrupt() -> InterruptGuard {
    with(|s| {
        if s.holds == 0 {
            s.interrupted = false;
        }
        s.holds += 1;
    });
    InterruptGuard(())
}

/// See [`delete_on_exit`].
#[derive(Debug)]
pub struct PodGuard(u64);

impl Drop for PodGuard {
    fn drop(&mut self) {
        with(|s| s.pods.retain(|(id, ..)| *id != self.0));
    }
}

/// Delete `pod` if a signal ends k9rs while the guard lives.
pub fn delete_on_exit(client: Client, pod: NodeShell) -> PodGuard {
    PodGuard(with(|s| {
        s.next += 1;
        s.pods.push((s.next, client, pod));
        s.next
    }))
}

async fn received(signal: i32) {
    let pods = {
        let mut guard = state();
        let s = guard.get_or_insert_with(State::default);
        if signal == INTERRUPT && s.holds > 0 {
            s.interrupted = true;
            return;
        }
        std::mem::take(&mut s.pods)
    };
    for (_, client, pod) in pods {
        let delete = delete_node_shell(&client, &pod);
        // Nothing useful can be said when leaving fails to clean up; the next
        // node shell sweeps what is left.
        let _ = tokio::time::timeout(CLEANUP, delete).await;
    }
    let _ = k9rs_tui::terminal::restore();
    std::process::exit(128 + signal);
}

#[cfg(unix)]
fn listen() {
    use tokio::signal::unix::{SignalKind, signal};
    for kind in [
        SignalKind::interrupt(),
        SignalKind::terminate(),
        SignalKind::hangup(),
    ] {
        match signal(kind) {
            Ok(mut stream) => {
                tokio::spawn(async move {
                    while stream.recv().await.is_some() {
                        received(kind.as_raw_value()).await;
                    }
                });
            }
            Err(e) => tracing::warn!(error = %e, "cannot handle a signal"),
        }
    }
}

#[cfg(windows)]
fn listen() {
    use tokio::signal::windows::{ctrl_c, ctrl_close};
    match ctrl_c() {
        Ok(mut stream) => {
            tokio::spawn(async move {
                while stream.recv().await.is_some() {
                    received(INTERRUPT).await;
                }
            });
        }
        Err(e) => tracing::warn!(error = %e, "cannot handle ctrl-c"),
    }
    match ctrl_close() {
        Ok(mut stream) => {
            tokio::spawn(async move {
                while stream.recv().await.is_some() {
                    received(1).await;
                }
            });
        }
        Err(e) => tracing::warn!(error = %e, "cannot handle the console closing"),
    }
}
