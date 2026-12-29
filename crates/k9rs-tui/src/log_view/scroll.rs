//! Where the view is: following, pausing and scrolling.

use super::LogView;

impl LogView {
    /// Index of the first visible entry.
    pub(super) fn top_idx(&self) -> usize {
        if self.follow {
            self.follow_top()
        } else {
            self.idx_of(self.top_id)
        }
    }

    /// First entry index shown while following: the last `height` entries (the
    /// drawing code trims wrapped rows from the top).
    fn follow_top(&self) -> usize {
        let h = self.height.max(1);
        (0..self.ring.len())
            .rev()
            .filter(|&i| self.shown_idx(i))
            .nth(h - 1)
            .unwrap_or(0)
    }

    pub(super) fn max_top(&self) -> usize {
        if self.cfg.wrap {
            (0..self.ring.len())
                .rev()
                .find(|&i| self.shown_idx(i))
                .unwrap_or(0)
        } else {
            self.follow_top()
        }
    }

    pub(super) fn scroll_to_idx(&mut self, idx: usize) {
        self.top_id = self.first_id + idx.min(self.max_top());
    }

    /// The entry `delta` shown entries away from `from`; hidden ones don't count.
    fn step_shown(&self, from: usize, delta: isize) -> usize {
        let n = self.ring.len();
        // What is on screen starts at the first shown entry from `from` on.
        let mut at = (from..n).find(|&i| self.shown_idx(i)).unwrap_or(from);
        for _ in 0..delta.unsigned_abs() {
            let next = if delta < 0 {
                (0..at).rev().find(|&i| self.shown_idx(i))
            } else {
                (at + 1..n).find(|&i| self.shown_idx(i))
            };
            match next {
                Some(i) => at = i,
                None => break,
            }
        }
        at
    }

    pub(super) fn scroll_by(&mut self, delta: isize) {
        let cur = self.top_idx();
        if delta < 0 {
            self.follow = false;
        }
        let base = if self.follow { self.max_top() } else { cur };
        self.scroll_to_idx(self.step_shown(base, delta));
    }

    pub(super) fn pause_at_current(&mut self) {
        if self.follow {
            self.top_id = self.first_id + self.top_idx().min(self.max_top());
            self.follow = false;
        }
    }

    pub(super) fn resume_follow(&mut self) {
        self.follow = true;
    }
}
