//! Process signals, handled in one place.
//!
//! The handlers are installed at start-up ([`install`]), or by the first use
//! of anything here. A signal still ends k9rs (terminal restored, exit status `128 + n`), except:
//!
//! * while an [`InterruptGuard`] lives, and shortly after, `SIGINT` (ctrl-c on
//!   a terminal in cooked mode) is left to the child in the foreground, so
//!   ctrl-c in a plugin, editor or credential prompt ends that and not k9rs.
//!   [`run_interruptible`] also ends a child that does not react to it;
//! * pods registered with [`delete_on_exit`] are deleted before leaving.

use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use k9rs_kube::exec::{NodeShell, delete_node_shell};
use kube::Client;

/// How long leaving waits for the pods to be deleted.
const CLEANUP: Duration = Duration::from_secs(5);

const INTERRUPT: i32 = 2;

/// A `SIGINT` handled this soon after the last guard is gone was meant for the
/// child: it is delivered to a task, which may only get to run after the child
/// has died of the same signal and the terminal has been taken back.
const LATE: Duration = Duration::from_secs(2);

/// How long after ctrl-c a child that is still running is interrupted again
/// (a shell can lose a signal that arrives just before it starts to read),
/// then killed, then no longer waited for.
const AGAIN: Duration = Duration::from_secs(1);
const KILL: Duration = Duration::from_secs(2);
const GIVE_UP: Duration = Duration::from_secs(4);

#[derive(Default)]
struct State {
    listening: bool,
    holds: usize,
    interrupted: bool,
    /// When the last guard was dropped.
    released: Option<Instant>,
    next: u64,
    pods: Vec<(u64, Client, NodeShell)>,
}

impl State {
    fn hold(&mut self) {
        if self.holds == 0 {
            self.interrupted = false;
        }
        self.holds += 1;
    }

    fn release(&mut self) {
        self.holds = self.holds.saturating_sub(1);
        if self.holds == 0 {
            self.released = Some(Instant::now());
        }
    }

    /// Take a `SIGINT` handled at `now`. `false`: it is for k9rs, which ends.
    fn interrupt(&mut self, now: Instant) -> bool {
        if self.holds > 0 {
            self.interrupted = true;
            return true;
        }
        self.released
            .is_some_and(|at| now.saturating_duration_since(at) < LATE)
    }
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

/// Start handling signals, so that one received at any time restores the
/// terminal. Needs a tokio runtime.
pub fn install() {
    with(|_| ());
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
        with(State::release);
    }
}

/// Keep `SIGINT` from ending k9rs while the guard lives.
pub fn hold_interrupt() -> InterruptGuard {
    with(State::hold);
    InterruptGuard(())
}

/// Run `job`, which waits for a child that owns the terminal, so that ctrl-c
/// always gets the terminal back: a child that outlives it is interrupted
/// again, then killed with everything it started, and if `job` still does not
/// finish, it is left behind and this returns. Blocks.
pub fn run_interruptible(job: Box<dyn FnOnce() + Send>) {
    let guard = hold_interrupt();
    let (done, wait) = std::sync::mpsc::channel();
    let runtime = tokio::runtime::Handle::try_current().ok();
    std::thread::spawn(move || {
        let _runtime = runtime.as_ref().map(tokio::runtime::Handle::enter);
        job();
        let _ = done.send(());
    });
    let mut since = None;
    let (mut again, mut killed) = (false, false);
    // A job that panicked has dropped its sender.
    while wait.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
        if !guard.interrupted() {
            continue;
        }
        let waited = since.get_or_insert_with(Instant::now).elapsed();
        if waited >= GIVE_UP {
            tracing::warn!("a child did not end after ctrl-c: no longer waiting for it");
            return;
        }
        if waited >= KILL && !std::mem::replace(&mut killed, true) {
            children::signal(children::Signal::Kill);
        } else if waited >= AGAIN && !std::mem::replace(&mut again, true) {
            children::signal(children::Signal::Interrupt);
        }
    }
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
        if signal == INTERRUPT && s.interrupt(Instant::now()) {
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

/// The processes that share the terminal with k9rs.
#[cfg(unix)]
mod children {
    use std::process::Command;

    use rustix::process::{Pid, kill_process};

    use rustix::process::Signal as Raw;

    #[derive(Debug, Clone, Copy)]
    pub(super) enum Signal {
        Interrupt,
        Kill,
    }

    /// `(pid, parent, process group)`.
    pub(super) type Proc = (i32, i32, i32);

    /// Send `signal` to the foreground children of this process and to all
    /// they started.
    pub(super) fn signal(signal: Signal) {
        let signal = match signal {
            Signal::Interrupt => Raw::INT,
            Signal::Kill => Raw::KILL,
        };
        let Ok(me) = i32::try_from(std::process::id()) else {
            return;
        };
        // All are listed before any is signalled: the orphans of a killed
        // process are no longer found through it.
        for pid in foreground(&list(), me, reads_our_input) {
            if let Some(pid) = Pid::from_raw(pid) {
                // It may have ended meanwhile.
                let _ = kill_process(pid, signal);
            }
        }
    }

    /// The children of `me` in its process group that `ours` accepts, and their
    /// descendants. Background work (piped input, or a group of its own) is
    /// left alone.
    pub(super) fn foreground(procs: &[Proc], me: i32, ours: impl Fn(i32) -> bool) -> Vec<i32> {
        let Some(group) = procs.iter().find(|p| p.0 == me).map(|p| p.2) else {
            return Vec::new();
        };
        let mut found: Vec<i32> = procs
            .iter()
            .filter(|&&(pid, parent, g)| parent == me && g == group && ours(pid))
            .map(|p| p.0)
            .collect();
        let mut next = 0;
        while let Some(&parent) = found.get(next) {
            next += 1;
            for &(pid, ppid, _) in procs {
                if ppid == parent && !found.contains(&pid) {
                    found.push(pid);
                }
            }
        }
        found
    }

    /// Is the standard input of `pid` the one k9rs has? Where the system cannot
    /// say (no `/proc`), yes.
    fn reads_our_input(pid: i32) -> bool {
        let input = |who: &str| std::fs::read_link(format!("/proc/{who}/fd/0")).ok();
        input("self").is_none_or(|ours| input(&pid.to_string()) == Some(ours))
    }

    fn list() -> Vec<Proc> {
        if let Ok(dir) = std::fs::read_dir("/proc") {
            return dir
                .filter_map(|e| {
                    let pid = e.ok()?.file_name().to_str()?.parse().ok()?;
                    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                    // `pid (name) state ppid pgrp …`; the name may hold anything.
                    let mut rest = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
                    Some((pid, rest.next()?.parse().ok()?, rest.next()?.parse().ok()?))
                })
                .collect();
        }
        // macOS and the BSDs.
        let Ok(out) = Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,pgid="])
            .stdin(std::process::Stdio::null())
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut n = l.split_whitespace().map(str::parse);
                Some((n.next()?.ok()?, n.next()?.ok()?, n.next()?.ok()?))
            })
            .collect()
    }
}

/// Windows ends the console's processes itself.
#[cfg(not(unix))]
mod children {
    #[derive(Debug, Clone, Copy)]
    pub(super) enum Signal {
        Interrupt,
        Kill,
    }

    pub(super) fn signal(_: Signal) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interrupt_is_the_childs_while_held_and_just_after() {
        let mut s = State::default();
        let now = Instant::now();
        assert!(!s.interrupt(now), "nothing held: k9rs ends");
        s.hold();
        assert!(s.interrupt(now));
        assert!(s.interrupted);
        s.release();
        // Handled late, after the child died of it and the guard is gone.
        assert!(s.interrupt(Instant::now()));
        assert!(!s.interrupt(Instant::now() + LATE));
        s.hold();
        assert!(!s.interrupted, "a new hold starts afresh");
    }

    #[cfg(unix)]
    #[test]
    fn only_foreground_children_and_their_descendants_are_signalled() {
        // 1 is k9rs (group 1); 2 a plugin with a child 3 in another group and a
        // grandchild 4; 5 runs in the background; 6 has other input.
        let procs = [
            (1, 0, 1),
            (2, 1, 1),
            (3, 2, 3),
            (4, 3, 3),
            (5, 1, 5),
            (6, 1, 1),
            (7, 0, 1),
        ];
        let found = children::foreground(&procs, 1, |pid| pid != 6);
        assert_eq!(found, [2, 3, 4]);
    }
}
