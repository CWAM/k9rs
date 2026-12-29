//! The bounded ring of lines: adding, marking, dropping and reading them back.

use std::sync::Arc;
use std::time::Duration;

use crate::log_json;

#[cfg(doc)]
use super::PIPE_COMMAND;
use super::ingest::{is_clean, strip_ansi};
use super::jaq::JAQ_PUSH_SETTLE;
use super::{Entry, LogLine, LogView};

impl LogView {
    /// Append a line, dropping (and counting) the oldest when full.
    pub fn push(&mut self, line: LogLine) {
        self.push_many([line]);
    }

    fn append(&mut self, line: LogLine) {
        if self.follow && !self.cfg.column_lock {
            self.hscroll = 0;
        }
        let source = self.intern(&line.source);
        let text = if is_clean(&line.text) {
            line.text
        } else {
            strip_ansi(&line.text)
        };
        let json = log_json::detect(&text).map(Box::new);
        let level = json.as_deref().and_then(log_json::level_of);
        self.json_seen |= json.is_some();
        let entry = Entry {
            source,
            ts: line.ts,
            text,
            level,
            json,
            derived: None,
            mark: false,
        };
        self.store(entry);
    }

    /// k9s `m`: a line across the view after what is there now, to tell what
    /// comes next apart. Following resumes.
    pub fn mark(&mut self) {
        self.store(Entry {
            source: Arc::from(""),
            ts: None,
            text: String::new(),
            level: None,
            json: None,
            derived: None,
            mark: true,
        });
        self.resume_follow();
    }

    /// Put `entry` at the end of the ring.
    fn store(&mut self, entry: Entry) {
        self.submit_jaq(self.first_id + self.ring.len(), &entry);
        if !self.query.is_empty() && self.entry_matches(&entry) {
            self.match_count += 1;
        }
        self.ring.push_back(entry);
        while self.ring.len() > self.cfg.buffer.max(1) {
            if let Some(old) = self.ring.pop_front()
                && !self.query.is_empty()
                && self.entry_matches(&old)
            {
                self.match_count = self.match_count.saturating_sub(1);
            }
            self.first_id += 1;
            self.dropped += 1;
        }
        self.dirty = true;
    }

    /// Append many lines.
    pub fn push_many(&mut self, lines: impl IntoIterator<Item = LogLine>) {
        let caught_up = self.jaq_waiting == 0;
        for l in lines {
            self.append(l);
        }
        self.poll_jaq(if caught_up {
            JAQ_PUSH_SETTLE
        } else {
            Duration::ZERO
        });
    }

    /// Buffered line count.
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    /// `true` when nothing is buffered.
    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Lines dropped from the ring since the last clear.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Text of the buffered lines, oldest first.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.ring.iter().map(|e| e.text.as_str())
    }

    /// The raw text of the buffered lines, oldest first, one per line (each
    /// ending in `\n`). With `filtered`, only lines that pass the level, source
    /// and field filters are included, as on screen. The search query does not
    /// hide lines, so it is ignored here. This is the text the `|` key pipes
    /// (see [`PIPE_COMMAND`]).
    pub fn visible_text(&self, filtered: bool) -> String {
        let mut out = String::new();
        for (i, e) in self.ring.iter().enumerate() {
            // A command reading the text should see the log only.
            if e.mark || (filtered && !self.shown_idx(i)) {
                continue;
            }
            out.push_str(if filtered { e.body() } else { &e.text });
            out.push('\n');
        }
        out
    }

    fn intern(&mut self, s: &str) -> Arc<str> {
        if let Some(a) = self.sources.iter().find(|a| &***a == s) {
            return Arc::clone(a);
        }
        let a: Arc<str> = Arc::from(s);
        self.sources.push(Arc::clone(&a));
        a
    }

    /// Drop every buffered line and reset scrolling and the dropped counter.
    pub fn clear(&mut self) {
        self.first_id += self.ring.len();
        self.ring.clear();
        self.json_seen = false;
        self.dropped = 0;
        self.match_count = 0;
        self.current = None;
        self.top_id = self.first_id;
        self.hscroll = 0;
    }

    pub(super) fn idx_of(&self, id: usize) -> usize {
        id.saturating_sub(self.first_id)
            .min(self.ring.len().saturating_sub(1))
    }
}
