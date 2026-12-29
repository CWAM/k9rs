//! The search query and the level, source and field filters.

use k9rs_filter::FilterSpec;

use crate::log_json::{JsonQuery, LevelFilter};

use super::{Entry, LogView};

/// A log search is plain text: `app=web` means those characters, not the
/// label selector it would be in a table filter.
fn text_spec(q: &str) -> FilterSpec {
    let spec = FilterSpec::compile(q);
    if spec.label_selector().is_none() && !q.starts_with("-l") {
        return spec;
    }
    let (bang, rest) = q.strip_prefix('!').map_or(("", q), |r| ("!", r));
    // The group keeps regex meaning while hiding the selector shape.
    let grouped = FilterSpec::compile(&format!("{bang}(?:{rest})"));
    if grouped.matches(rest) == bang.is_empty() {
        grouped
    } else {
        // Not a usable regex: match the characters themselves.
        FilterSpec::compile(&format!("{bang}(?:{})", escape_regex(rest)))
    }
}

fn escape_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl LogView {
    /// Number of lines matching the search.
    pub fn match_count(&self) -> usize {
        self.match_count
    }

    /// Number of buffered lines that pass the level, source and field filters.
    pub fn shown_count(&self) -> usize {
        (0..self.ring.len()).filter(|&i| self.shown_idx(i)).count()
    }

    /// The current level filter (`L`).
    pub fn level_filter(&self) -> LevelFilter {
        self.level_filter
    }

    /// Mute or unmute a source by name (what the `P` list toggles). Returns
    /// `true` when the source is now muted.
    pub fn set_source_muted(&mut self, source: &str, muted: bool) -> bool {
        if muted {
            self.muted.insert(source.to_owned());
        } else {
            self.muted.remove(source);
        }
        self.recount();
        muted
    }

    /// Whether the field clauses of the query apply: JSON mode and a query with
    /// at least one `field=value` / `field~regex` term.
    pub(super) fn field_active(&self) -> bool {
        self.cfg.json_pretty && self.json_seen && self.field_query.is_some()
    }

    /// Whether `e` matches the query. With field clauses in JSON mode, the whole
    /// query is a field query; otherwise it is the plain text query.
    pub(super) fn entry_matches(&self, e: &Entry) -> bool {
        if e.mark {
            return false;
        }
        match &self.field_query {
            Some(q) if self.field_active() => q.matches(e.json.as_deref(), &e.text),
            _ => self.spec.matches(e.body()),
        }
    }

    /// Whether `e` is drawn: passes the level filter, its source is not muted,
    /// and (with field clauses) it matches them.
    fn shown(&self, e: &Entry) -> bool {
        // No filter is about the user's own marks.
        if e.mark {
            return true;
        }
        self.level_filter.allows(e.level)
            && !self.muted.contains(&*e.source)
            && (!self.field_active() || self.entry_matches(e))
            && (self.jaq.is_none() || e.derived.is_some())
    }

    pub(super) fn shown_idx(&self, idx: usize) -> bool {
        self.shown(&self.ring[idx])
    }

    /// A search hit that is also on screen.
    fn hit(&self, idx: usize) -> bool {
        self.shown_idx(idx) && self.entry_matches(&self.ring[idx])
    }

    /// Recompute the match count for the current query.
    pub(super) fn recount(&mut self) {
        self.match_count = if self.query.is_empty() {
            0
        } else {
            self.ring.iter().filter(|e| self.entry_matches(e)).count()
        };
    }

    pub(super) fn step_match(&mut self, forward: bool) {
        if self.query.is_empty() || self.ring.is_empty() {
            return;
        }
        let n = self.ring.len();
        let start = self
            .current
            .map_or_else(|| self.top_idx(), |id| self.idx_of(id));
        let found = (1..=n).find_map(|k| {
            let i = if forward {
                (start + k) % n
            } else {
                (start + n - (k % n)) % n
            };
            self.hit(i).then_some(i)
        });
        if let Some(i) = found {
            self.current = Some(self.first_id + i);
            self.pause_at_current();
            let h = self.height.max(1);
            let top = self.idx_of(self.top_id);
            if i < top || i >= top + h {
                self.scroll_to_idx(i.saturating_sub(h / 3));
            }
        }
    }

    pub(super) fn set_query(&mut self, q: &str) {
        q.clone_into(&mut self.query);
        self.spec = text_spec(q);
        self.field_query = JsonQuery::parse(q);
        self.recount();
        self.current = None;
        if !q.is_empty() {
            // Following: the newest match. Paused: first match at/after the top, else wrap.
            let n = self.ring.len();
            let first = if self.follow {
                (0..n).rev().find(|&i| self.hit(i))
            } else {
                let top = self.top_idx();
                (0..n).map(|k| (top + k) % n.max(1)).find(|&i| self.hit(i))
            };
            if let Some(i) = first {
                self.current = Some(self.first_id + i);
                self.pause_at_current();
                let h = self.height.max(1);
                self.scroll_to_idx(i.saturating_sub(h / 3));
            }
        }
    }

    /// The spec whose text clause is highlighted: the query's text clause in
    /// field mode, otherwise the whole query.
    pub(super) fn highlight_spec(&self) -> &FilterSpec {
        match &self.field_query {
            Some(q) if self.field_active() => q.text_spec(),
            _ => &self.spec,
        }
    }
}
