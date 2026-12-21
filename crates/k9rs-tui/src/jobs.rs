//! Latest-wins background jobs (the gitui pattern).
//!
//! Filtering and sorting tens of thousands of rows must not block rendering.
//! [`LatestWins`] runs a computation on an [`Executor`] and keeps only the result
//! of the **most recently submitted** job: every submit bumps a generation
//! counter, and results of older generations are dropped when they arrive (a job
//! that has not started yet also skips its work when it is already stale).
//!
//! ```
//! use k9rs_tui::jobs::{Inline, LatestWins};
//! use std::sync::Arc;
//!
//! let mut jobs = LatestWins::new(Arc::new(Inline));
//! jobs.submit(|| 1 + 1);
//! assert_eq!(jobs.poll(), Some(2));
//! assert_eq!(jobs.poll(), None);
//! ```

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// A unit of work.
pub type Job = Box<dyn FnOnce() + Send + 'static>;

/// Where jobs run.
pub trait Executor: Send + Sync {
    /// Run `job` somewhere, at some point. Must not block the caller.
    fn spawn(&self, job: Job);
}

/// Tokio's blocking pool when a runtime is available, else a plain thread.
#[derive(Debug, Default, Clone, Copy)]
pub struct Blocking;

impl Executor for Blocking {
    fn spawn(&self, job: Job) {
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                drop(h.spawn_blocking(job));
            }
            Err(_) => {
                drop(std::thread::spawn(job));
            }
        }
    }
}

/// Runs the job immediately on the calling thread (small inputs, tests).
#[derive(Debug, Default, Clone, Copy)]
pub struct Inline;

impl Executor for Inline {
    fn spawn(&self, job: Job) {
        job();
    }
}

/// Queues jobs until [`Manual::run_all`] / [`Manual::run_next`]: lets tests
/// control the order in which jobs finish.
#[derive(Default)]
pub struct Manual {
    queue: Mutex<VecDeque<Job>>,
}

impl Manual {
    /// An empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of queued jobs.
    pub fn pending(&self) -> usize {
        self.queue.lock().map_or(0, |q| q.len())
    }

    /// Run the oldest queued job. Returns `false` if none was queued.
    pub fn run_next(&self) -> bool {
        let job = self.queue.lock().ok().and_then(|mut q| q.pop_front());
        job.map(|j| j()).is_some()
    }

    /// Run every queued job, oldest first.
    pub fn run_all(&self) {
        while self.run_next() {}
    }

    /// Run the newest queued job first, then the rest (simulates a slow old job).
    pub fn run_newest_first(&self) {
        loop {
            let job = self.queue.lock().ok().and_then(|mut q| q.pop_back());
            match job {
                Some(j) => j(),
                None => break,
            }
        }
    }
}

impl Executor for Manual {
    fn spawn(&self, job: Job) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(job);
        }
    }
}

/// Runs jobs on an [`Executor`], keeping only the newest result.
pub struct LatestWins<T: Send + 'static> {
    exec: Arc<dyn Executor>,
    generation: Arc<AtomicU64>,
    tx: Sender<(u64, T)>,
    rx: Receiver<(u64, T)>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Generation of the last result handed out by `poll`.
    delivered: u64,
}

impl<T: Send + 'static> LatestWins<T> {
    /// A new job slot on `exec`.
    pub fn new(exec: Arc<dyn Executor>) -> Self {
        let (tx, rx) = channel();
        Self {
            exec,
            generation: Arc::new(AtomicU64::new(0)),
            tx,
            rx,
            wake: None,
            delivered: 0,
        }
    }

    /// Call `wake` (from the worker thread) whenever a current result is ready, so
    /// the UI can request a redraw. Typically sends [`k9rs_core::Action::Render`].
    #[must_use]
    pub fn with_wake(mut self, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.wake = Some(wake);
        self
    }

    /// Start `work`; any earlier unfinished job becomes stale. Returns its generation.
    pub fn submit(&self, work: impl FnOnce() -> T + Send + 'static) -> u64 {
        let id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let current = Arc::clone(&self.generation);
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        self.exec.spawn(Box::new(move || {
            if current.load(Ordering::SeqCst) != id {
                return; // superseded before it started
            }
            let out = work();
            if current.load(Ordering::SeqCst) == id
                && tx.send((id, out)).is_ok()
                && let Some(w) = wake
            {
                w();
            }
        }));
        id
    }

    /// The result of the newest job if it has finished since the last poll.
    /// Stale results are discarded.
    pub fn poll(&mut self) -> Option<T> {
        let newest = self.generation.load(Ordering::SeqCst);
        let mut out = None;
        while let Ok((id, v)) = self.rx.try_recv() {
            if id == newest && id > self.delivered {
                self.delivered = id;
                out = Some(v);
            }
        }
        out
    }

    /// Forget everything in flight: pending results become stale.
    pub fn cancel(&mut self) {
        let g = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.delivered = g;
    }

    /// Is the newest submitted job still running (or queued)?
    pub fn is_pending(&self) -> bool {
        self.delivered < self.generation.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_delivers_once() {
        let mut j = LatestWins::new(Arc::new(Inline));
        assert!(!j.is_pending());
        j.submit(|| "a");
        assert!(j.is_pending());
        assert_eq!(j.poll(), Some("a"));
        assert!(!j.is_pending());
        assert_eq!(j.poll(), None);
    }

    #[test]
    fn stale_results_are_dropped() {
        let exec = Arc::new(Manual::new());
        let mut j = LatestWins::new(exec.clone());
        j.submit(|| 1);
        j.submit(|| 2);
        j.submit(|| 3);
        assert_eq!(exec.pending(), 3);
        exec.run_all();
        assert_eq!(j.poll(), Some(3));
        assert_eq!(j.poll(), None);
    }

    #[test]
    fn old_job_finishing_last_does_not_overwrite() {
        let exec = Arc::new(Manual::new());
        let mut j = LatestWins::new(exec.clone());
        j.submit(|| "old");
        j.submit(|| "new");
        exec.run_newest_first();
        assert_eq!(j.poll(), Some("new"));
        assert_eq!(j.poll(), None);
    }

    #[test]
    fn result_arriving_after_resubmit_is_stale() {
        let exec = Arc::new(Manual::new());
        let mut j = LatestWins::new(exec.clone());
        j.submit(|| 1);
        assert!(exec.run_next());
        // Finished, but a newer job supersedes it before it is polled.
        j.submit(|| 2);
        assert_eq!(j.poll(), None);
        assert!(j.is_pending());
        exec.run_all();
        assert_eq!(j.poll(), Some(2));
    }

    #[test]
    fn wake_fires_only_for_current_results() {
        let exec = Arc::new(Manual::new());
        let hits = Arc::new(AtomicU64::new(0));
        let h = hits.clone();
        let mut j = LatestWins::new(exec.clone()).with_wake(Arc::new(move || {
            h.fetch_add(1, Ordering::SeqCst);
        }));
        j.submit(|| 1);
        j.submit(|| 2);
        exec.run_all();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(j.poll(), Some(2));
    }

    #[test]
    fn blocking_executor_runs_on_a_thread_without_runtime() {
        let mut j = LatestWins::new(Arc::new(Blocking));
        j.submit(|| 7);
        for _ in 0..200 {
            if let Some(v) = j.poll() {
                assert_eq!(v, 7);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("job did not finish");
    }
}
