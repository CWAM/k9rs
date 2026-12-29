//! The `jaq` expression of the view and the thread that runs it.

use std::time::{Duration, Instant};

use crate::log_jaq::Worker;

use super::{Entry, LogView};

/// A `jaq` expression is switched off when its thread finishes no line for this
/// long while lines are waiting.
pub(super) const JAQ_BUDGET: Duration = Duration::from_secs(2);

/// How long a new expression is waited for, so that a quick one applies to the
/// next frame.
const JAQ_SETTLE: Duration = Duration::from_millis(200);

/// The same for new lines, while the thread is otherwise caught up.
pub(super) const JAQ_PUSH_SETTLE: Duration = Duration::from_millis(20);

impl LogView {
    /// Send the line with `id` to the `jaq` thread, if it has to see it.
    pub(super) fn submit_jaq(&mut self, id: usize, entry: &Entry) {
        let Some(worker) = &self.jaq else { return };
        if entry.json.is_none() || !worker.submit(id, entry.text.clone()) {
            return;
        }
        if self.jaq_waiting == 0 {
            self.jaq_progress = Instant::now();
        }
        self.jaq_waiting += 1;
    }

    /// Take over the results that are ready, waiting up to `patience` for the
    /// outstanding ones, and give up on an expression that is too slow.
    pub(super) fn poll_jaq(&mut self, patience: Duration) {
        let deadline = Instant::now() + patience;
        let mut changed = false;
        while self.jaq_waiting > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(done) = self.jaq.as_ref().and_then(|w| w.result(left)) else {
                break;
            };
            self.jaq_waiting -= 1;
            self.jaq_progress = Instant::now();
            // Lines that have left the buffer meanwhile are ignored.
            if let Some(entry) = done
                .id
                .checked_sub(self.first_id)
                .and_then(|i| self.ring.get_mut(i))
            {
                entry.derived = done.output;
                changed = true;
            }
        }
        // A thread that falls ever further behind would queue without limit.
        let behind = self.jaq_waiting > self.cfg.buffer.max(1) * 4;
        let stuck = self.jaq_waiting > 0 && self.jaq_progress.elapsed() > self.jaq_budget;
        if behind || stuck {
            self.drop_jaq();
            self.jaq_notice = Some("jaq switched off: too slow".into());
            changed = true;
        }
        if changed {
            if !self.query.is_empty() {
                self.recount();
            }
            self.dirty = true;
        }
    }

    fn drop_jaq(&mut self) {
        self.jaq = None;
        self.jaq_waiting = 0;
        for e in &mut self.ring {
            e.derived = None;
        }
    }

    /// Show JSON records through the `jaq` expression `expr` (lines that are
    /// not JSON are hidden meanwhile); an empty one switches it off.
    ///
    /// The expression runs on a [`Worker`]: lines appear as they are done, and
    /// one that takes too long is switched off with a notice (and, in a child
    /// process, stopped).
    ///
    /// # Errors
    /// The expression is refused (see [`Jaq::compile`](crate::log_jaq::Jaq::compile)).
    /// The view is then left as it was.
    pub fn set_jaq(&mut self, expr: &str) -> Result<(), String> {
        let worker = match expr.trim() {
            "" => None,
            e => Some(Worker::start(e, self.wake.clone())?),
        };
        self.drop_jaq();
        self.jaq = worker;
        self.jaq_notice = None;
        if let Some(worker) = &self.jaq {
            for (i, e) in self.ring.iter().enumerate() {
                if e.json.is_some() && worker.submit(self.first_id + i, e.text.clone()) {
                    self.jaq_waiting += 1;
                }
            }
            self.jaq_progress = Instant::now();
            self.poll_jaq(JAQ_SETTLE);
        }
        self.current = None;
        self.top_id = self.first_id;
        self.recount();
        self.dirty = true;
        Ok(())
    }

    /// The `jaq` expression in force.
    pub fn jaq_expr(&self) -> Option<&str> {
        self.jaq.as_ref().map(Worker::expr)
    }
}
