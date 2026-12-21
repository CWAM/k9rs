//! [`LogView`]: a streaming log viewer.
//!
//! The view is kube-free: the binary adapts the data plane's events to
//! [`LogLine`] / [`LogStatus`] and feeds them through [`LogView::push`] and
//! [`LogView::set_status`].
//!
//! * A bounded ring buffer (`buffer` lines) keeps memory flat. Overflow is
//!   **counted and shown** ("N lines dropped"), never silent.
//! * Follow mode pins the view to the newest line; any upward scroll pauses it
//!   and `f` / `End` resumes.
//! * Only visible lines are laid out (wrapping and horizontal scrolling cost
//!   O(visible), not O(buffer)), so very long lines and huge buffers stay fast.
//! * ANSI escape sequences are stripped when a line is pushed, so raw escape
//!   codes never reach the terminal buffer.
//! * Search (`SetFilter` is the query, smart-case via `k9rs-filter`) highlights
//!   matches; `n` / `N` jump between them.
//!
//! Keys: `t` timestamps, `T` UTC/local, `w` wrap, `p` source prefix, `f` follow,
//! `c` clear, `s` save, arrows / `j` `k` / `h` `l` / page keys to scroll.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use k9rs_core::{Action, Key, KeyCode};
use k9rs_filter::FilterSpec;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthChar;

use crate::component::{Component, KeyHint};
use crate::input::MouseInput;
use crate::keymap::{KeyMatcher, Keymap, Lookup, ids};
use crate::theme::Theme;

/// Default ring buffer size, as in k9s (`logger.buffer`).
pub const DEFAULT_BUFFER: usize = 5000;
const HSCROLL_STEP: usize = 8;
const WHEEL_STEP: usize = 3;

/// One log line as the view receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Which container produced it, e.g. `web-1/app`.
    pub source: String,
    /// API timestamp, if known.
    pub ts: Option<Timestamp>,
    /// The text (escape sequences are stripped on entry).
    pub text: String,
}

/// Connection state shown in the status line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LogStatus {
    /// Opening the stream.
    #[default]
    Connecting,
    /// Receiving.
    Live,
    /// Lost; retrying.
    Reconnecting {
        /// Consecutive failed attempts.
        attempt: u32,
    },
    /// Finished.
    Ended {
        /// Human-readable reason.
        reason: String,
    },
}

/// Settings of a [`LogView`].
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct LogViewConfig {
    /// Title / source description, e.g. `default/web`.
    pub title: String,
    /// Namespace, used in saved file names.
    pub namespace: String,
    /// Pod name, used in saved file names.
    pub pod: String,
    /// Ring buffer capacity (`logger.buffer`).
    pub buffer: usize,
    /// Start with timestamps shown (`logger.showTime`).
    pub show_time: bool,
    /// Start with wrapping on (`logger.textWrap`).
    pub wrap: bool,
    /// Start in follow mode (inverse of `logger.disableAutoscroll`).
    pub follow: bool,
    /// Show timestamps in UTC instead of local time.
    pub utc: bool,
    /// Show the source prefix on each line (multi-container views).
    pub show_source: bool,
    /// Directory for saved buffers.
    pub save_dir: PathBuf,
}

impl Default for LogViewConfig {
    fn default() -> Self {
        Self {
            title: String::new(),
            namespace: String::new(),
            pod: String::new(),
            buffer: DEFAULT_BUFFER,
            show_time: false,
            wrap: false,
            follow: true,
            utc: false,
            show_source: false,
            save_dir: default_save_dir(),
        }
    }
}

/// `$XDG_STATE_HOME/k9rs/logs`, falling back to `~/.local/state/k9rs/logs`.
pub fn default_save_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("state")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("k9rs").join("logs")
}

#[derive(Debug)]
struct Entry {
    source: Arc<str>,
    ts: Option<Timestamp>,
    text: String,
}

/// One laid-out terminal cell.
struct Cell {
    ch: char,
    width: usize,
    style: Style,
}

/// A streaming log viewer. See the [module docs](self).
pub struct LogView {
    cfg: LogViewConfig,
    ring: VecDeque<Entry>,
    /// Absolute id of `ring[0]`.
    first_id: usize,
    dropped: u64,
    sources: Vec<Arc<str>>,
    follow: bool,
    /// Absolute id of the first visible entry (when not following).
    top_id: usize,
    hscroll: usize,
    status: LogStatus,
    picker_hint: Option<String>,
    window: Option<String>,
    query: String,
    spec: FilterSpec,
    match_count: usize,
    current: Option<usize>,
    dirty: bool,
    theme: Theme,
    keymap: Arc<Keymap>,
    matcher: KeyMatcher,
    height: usize,
    width: usize,
    now: fn() -> Timestamp,
}

impl LogView {
    /// A view with `cfg`.
    pub fn new(cfg: LogViewConfig) -> Self {
        Self {
            follow: cfg.follow,
            cfg,
            ring: VecDeque::new(),
            first_id: 0,
            dropped: 0,
            sources: Vec::new(),
            top_id: 0,
            hscroll: 0,
            status: LogStatus::default(),
            picker_hint: None,
            window: None,
            query: String::new(),
            spec: FilterSpec::default(),
            match_count: 0,
            current: None,
            dirty: true,
            theme: Theme::default(),
            keymap: Arc::new(Keymap::detail()),
            matcher: KeyMatcher::new(),
            height: 0,
            width: 0,
            now: Timestamp::now,
        }
    }

    /// Replace the theme.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Replace the keymap used for navigation keys.
    pub fn with_keymap(mut self, keymap: Arc<Keymap>) -> Self {
        self.keymap = keymap;
        self
    }

    /// Text shown in the status line about switching containers
    /// (e.g. `"containers: app, side"`). The binary owns the picker itself.
    pub fn set_picker_hint(&mut self, hint: impl Into<String>) {
        self.picker_hint = Some(hint.into());
        self.dirty = true;
    }

    /// Label of the time window the stream was opened with (`tail`, `5m`, …),
    /// shown in the status line.
    pub fn set_window_label(&mut self, label: impl Into<String>) {
        self.window = Some(label.into());
        self.dirty = true;
    }

    /// Append a line, dropping (and counting) the oldest when full.
    pub fn push(&mut self, line: LogLine) {
        let source = self.intern(&line.source);
        let entry = Entry {
            source,
            ts: line.ts,
            text: if is_clean(&line.text) {
                line.text
            } else {
                strip_ansi(&line.text)
            },
        };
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
        for l in lines {
            self.push(l);
        }
    }

    /// Update the connection state.
    pub fn set_status(&mut self, status: LogStatus) {
        self.status = status;
        self.dirty = true;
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

    /// Whether the view follows new lines.
    pub fn is_following(&self) -> bool {
        self.follow
    }

    /// Whether lines wrap.
    pub fn is_wrapped(&self) -> bool {
        self.cfg.wrap
    }

    /// Whether timestamps are shown.
    pub fn shows_time(&self) -> bool {
        self.cfg.show_time
    }

    /// Number of lines matching the search.
    pub fn match_count(&self) -> usize {
        self.match_count
    }

    /// Text of the buffered lines, oldest first.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.ring.iter().map(|e| e.text.as_str())
    }

    /// Write the buffer to `dir/<ns>_<pod>_<time>.log` and return the path.
    /// Lines carry their timestamp (RFC 3339, UTC) and, for multi-source views,
    /// their source.
    pub fn save_to(&self, dir: &Path) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let stamp = (self.now)().strftime("%Y%m%dT%H%M%SZ").to_string();
        let name = format!(
            "{}_{}_{stamp}.log",
            sanitize(&self.cfg.namespace),
            sanitize(&self.cfg.pod)
        );
        let path = dir.join(name);
        let mut out = String::new();
        for e in &self.ring {
            if let Some(ts) = e.ts {
                out.push_str(&ts.to_string());
                out.push(' ');
            }
            if self.cfg.show_source && !e.source.is_empty() {
                out.push('[');
                out.push_str(&e.source);
                out.push_str("] ");
            }
            out.push_str(&e.text);
            out.push('\n');
        }
        std::fs::write(&path, out)?;
        Ok(path)
    }

    fn intern(&mut self, s: &str) -> Arc<str> {
        if let Some(a) = self.sources.iter().find(|a| &***a == s) {
            return Arc::clone(a);
        }
        let a: Arc<str> = Arc::from(s);
        self.sources.push(Arc::clone(&a));
        a
    }

    fn entry_matches(&self, e: &Entry) -> bool {
        self.spec.matches(&e.text)
    }

    /// Drop every buffered line and reset scrolling and the dropped counter.
    pub fn clear(&mut self) {
        self.first_id += self.ring.len();
        self.ring.clear();
        self.dropped = 0;
        self.match_count = 0;
        self.current = None;
        self.top_id = self.first_id;
        self.hscroll = 0;
    }

    fn idx_of(&self, id: usize) -> usize {
        id.saturating_sub(self.first_id)
            .min(self.ring.len().saturating_sub(1))
    }

    /// Index of the first visible entry.
    fn top_idx(&self) -> usize {
        if self.follow {
            self.follow_top()
        } else {
            self.idx_of(self.top_id)
        }
    }

    /// First entry index shown while following: the last `height` entries (the
    /// drawing code trims wrapped rows from the top).
    fn follow_top(&self) -> usize {
        self.ring.len().saturating_sub(self.height.max(1))
    }

    fn max_top(&self) -> usize {
        if self.cfg.wrap {
            self.ring.len().saturating_sub(1)
        } else {
            self.ring.len().saturating_sub(self.height.max(1))
        }
    }

    fn scroll_to_idx(&mut self, idx: usize) {
        self.top_id = self.first_id + idx.min(self.max_top());
    }

    fn scroll_by(&mut self, delta: isize) {
        let cur = self.top_idx();
        if delta < 0 {
            self.follow = false;
        }
        let was_follow = self.follow;
        let base = if was_follow { self.max_top() } else { cur };
        self.scroll_to_idx(base.saturating_add_signed(delta));
    }

    fn pause_at_current(&mut self) {
        if self.follow {
            self.top_id = self.first_id + self.top_idx().min(self.max_top());
            self.follow = false;
        }
    }

    fn resume_follow(&mut self) {
        self.follow = true;
    }

    fn step_match(&mut self, forward: bool) {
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
            self.entry_matches(&self.ring[i]).then_some(i)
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

    fn set_query(&mut self, q: &str) {
        q.clone_into(&mut self.query);
        self.spec = FilterSpec::compile(q);
        self.match_count = if q.is_empty() {
            0
        } else {
            self.ring.iter().filter(|e| self.entry_matches(e)).count()
        };
        self.current = None;
        if !q.is_empty() {
            // Following: the newest match. Paused: first match at/after the top, else wrap.
            let n = self.ring.len();
            let first = if self.follow {
                (0..n).rev().find(|&i| self.entry_matches(&self.ring[i]))
            } else {
                let top = self.top_idx();
                (0..n)
                    .map(|k| (top + k) % n.max(1))
                    .find(|&i| self.entry_matches(&self.ring[i]))
            };
            if let Some(i) = first {
                self.current = Some(self.first_id + i);
                self.pause_at_current();
                let h = self.height.max(1);
                self.scroll_to_idx(i.saturating_sub(h / 3));
            }
        }
    }

    fn do_nav(&mut self, id: &str) -> bool {
        let page = isize::try_from(self.height.max(1)).unwrap_or(isize::MAX);
        match id {
            ids::UP => self.scroll_by(-1),
            ids::DOWN => self.scroll_by(1),
            ids::PAGE_UP => self.scroll_by(-page),
            ids::PAGE_DOWN => self.scroll_by(page),
            ids::HALF_UP => self.scroll_by(-(page / 2).max(1)),
            ids::HALF_DOWN => self.scroll_by((page / 2).max(1)),
            ids::TOP => {
                self.follow = false;
                self.top_id = self.first_id;
            }
            ids::BOTTOM => self.resume_follow(),
            ids::LEFT => self.hscroll = self.hscroll.saturating_sub(HSCROLL_STEP),
            ids::RIGHT => self.hscroll += HSCROLL_STEP,
            ids::TOGGLE_WIDE => {
                self.cfg.wrap = !self.cfg.wrap;
                self.hscroll = 0;
            }
            ids::SEARCH_NEXT => self.step_match(true),
            ids::SEARCH_PREV => self.step_match(false),
            _ => return false,
        }
        true
    }

    fn handle_key(&mut self, key: Key) -> Vec<Action> {
        let plain = !key.ctrl && !key.alt;
        if plain
            && !self.matcher.is_pending()
            && let KeyCode::Char(c) = key.code
        {
            let handled = match c {
                't' => {
                    self.cfg.show_time = !self.cfg.show_time;
                    true
                }
                'T' => {
                    self.cfg.utc = !self.cfg.utc;
                    true
                }
                'p' => {
                    self.cfg.show_source = !self.cfg.show_source;
                    true
                }
                'f' => {
                    if self.follow {
                        self.pause_at_current();
                    } else {
                        self.resume_follow();
                    }
                    true
                }
                'c' => {
                    self.clear();
                    true
                }
                's' => {
                    let msg = match self.save_to(&self.cfg.save_dir) {
                        Ok(p) => Action::Status(format!("saved {}", p.display())),
                        Err(e) => Action::Error(format!("cannot save log: {e}")),
                    };
                    return vec![msg, Action::Render];
                }
                _ => false,
            };
            if handled {
                return vec![Action::Render];
            }
        }
        match self.matcher.feed(&self.keymap, key) {
            Lookup::Action(id) if self.do_nav(&id) => vec![Action::Render],
            _ => Vec::new(),
        }
    }

    fn format_ts(&self, ts: Timestamp) -> String {
        const FMT: &str = "%Y-%m-%d %H:%M:%S%.3f";
        if self.cfg.utc {
            ts.strftime(FMT).to_string()
        } else {
            ts.to_zoned_datetime(TimeZone::system())
                .strftime(FMT)
                .to_string()
        }
    }

    /// Lay one entry out as styled cells (prefix + text with match highlight).
    fn cells(&self, idx: usize) -> Vec<Cell> {
        let e = &self.ring[idx];
        let dim = Style::default().add_modifier(Modifier::DIM);
        let mut cells = Vec::with_capacity(e.text.len() + 32);
        let push_str = |s: &str, style: Style, cells: &mut Vec<Cell>| {
            for ch in s.chars() {
                cells.push(Cell {
                    ch,
                    width: ch.width().unwrap_or(0),
                    style,
                });
            }
        };
        if self.cfg.show_time
            && let Some(ts) = e.ts
        {
            push_str(&self.format_ts(ts), dim, &mut cells);
            push_str(" ", dim, &mut cells);
        }
        if self.cfg.show_source && !e.source.is_empty() {
            push_str(&format!("[{}] ", e.source), self.theme.label, &mut cells);
        }
        let ranges = if self.query.is_empty() {
            Vec::new()
        } else {
            self.spec
                .matches_row(&e.text, &BTreeMap::new())
                .map(|m| m.ranges)
                .unwrap_or_default()
        };
        let is_current = self.current == Some(self.first_id + idx);
        let hl = if is_current {
            self.theme.match_current
        } else {
            self.theme.match_
        };
        for (byte, ch) in e.text.char_indices() {
            let hit = ranges.iter().any(|r| r.start <= byte && byte < r.end);
            cells.push(Cell {
                ch,
                width: ch.width().unwrap_or(0),
                style: if hit { hl } else { Style::default() },
            });
        }
        cells
    }

    /// Split cells into rows of at most `width` columns (always at least one row).
    fn wrap_rows(cells: &[Cell], width: usize) -> Vec<std::ops::Range<usize>> {
        let width = width.max(1);
        let mut rows = Vec::new();
        let (mut start, mut used) = (0, 0);
        for (i, c) in cells.iter().enumerate() {
            if used + c.width > width && i > start {
                rows.push(start..i);
                start = i;
                used = 0;
            }
            used += c.width;
        }
        rows.push(start..cells.len());
        rows
    }

    fn to_line(cells: &[Cell]) -> Line<'static> {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut run = String::new();
        let mut style = Style::default();
        for c in cells {
            if c.style != style && !run.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run), style));
            }
            style = c.style;
            run.push(c.ch);
        }
        if !run.is_empty() {
            spans.push(Span::styled(run, style));
        }
        Line::from(spans)
    }

    /// Visible rows for a body of `height` x `width`.
    fn visible_rows(&self, height: usize, width: usize) -> Vec<Line<'static>> {
        if self.ring.is_empty() || height == 0 {
            return Vec::new();
        }
        if self.follow {
            // Walk back from the newest entry until `height` rows are collected.
            let mut rows: Vec<Line<'static>> = Vec::new();
            let mut idx = self.ring.len();
            while idx > 0 && rows.len() < height {
                idx -= 1;
                let mut part = self.entry_rows(idx, width);
                part.extend(rows);
                rows = part;
            }
            let extra = rows.len().saturating_sub(height);
            rows.drain(..extra);
            rows
        } else {
            let mut rows = Vec::with_capacity(height);
            let mut idx = self.top_idx();
            while idx < self.ring.len() && rows.len() < height {
                rows.extend(self.entry_rows(idx, width));
                idx += 1;
            }
            rows.truncate(height);
            rows
        }
    }

    fn entry_rows(&self, idx: usize, width: usize) -> Vec<Line<'static>> {
        let cells = self.cells(idx);
        if self.cfg.wrap {
            Self::wrap_rows(&cells, width)
                .into_iter()
                .map(|r| Self::to_line(&cells[r]))
                .collect()
        } else {
            // Skip `hscroll` columns, keep `width` columns.
            let (mut col, mut from) = (0, cells.len());
            for (i, c) in cells.iter().enumerate() {
                if col >= self.hscroll {
                    from = i;
                    break;
                }
                col += c.width;
            }
            let mut used = 0;
            let mut to = from;
            for c in &cells[from..] {
                if used + c.width > width {
                    break;
                }
                used += c.width;
                to += 1;
            }
            vec![Self::to_line(&cells[from..to])]
        }
    }

    fn status_line(&self) -> Line<'static> {
        let (conn, style) = match &self.status {
            LogStatus::Connecting => ("connecting".to_owned(), self.theme.conn_warn),
            LogStatus::Live => ("live".to_owned(), self.theme.conn_ok),
            LogStatus::Reconnecting { attempt } => (
                format!("reconnecting (attempt {attempt})"),
                self.theme.conn_warn,
            ),
            LogStatus::Ended { reason } => (format!("ended: {reason}"), self.theme.conn_error),
        };
        let mut spans = vec![
            Span::styled(self.cfg.title.clone(), self.theme.label),
            Span::raw(" "),
            Span::styled(
                self.window
                    .as_ref()
                    .map_or_else(String::new, |w| format!("({w}) ")),
                self.theme.value,
            ),
            Span::styled(
                if self.follow { "[FOLLOW]" } else { "[PAUSED]" },
                self.theme.value,
            ),
            Span::raw(" "),
            Span::styled(conn, style),
            Span::raw(format!(" {} lines", self.ring.len())),
        ];
        if self.dropped > 0 {
            spans.push(Span::styled(
                format!(" {} lines dropped", self.dropped),
                self.theme.flash_error,
            ));
        }
        let mut flags = Vec::new();
        if self.cfg.wrap {
            flags.push("wrap");
        }
        if self.cfg.show_time {
            flags.push(if self.cfg.utc { "ts:utc" } else { "ts:local" });
        }
        if self.cfg.show_source {
            flags.push("src");
        }
        if !flags.is_empty() {
            spans.push(Span::raw(format!(" [{}]", flags.join(" "))));
        }
        if !self.query.is_empty() {
            spans.push(Span::raw(format!(
                " /{} ({})",
                self.query, self.match_count
            )));
        }
        if let Some(h) = &self.picker_hint {
            spans.push(Span::raw(format!(" {h}")));
        }
        Line::from(spans)
    }
}

impl Component for LogView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::Tick => {
                if std::mem::take(&mut self.dirty) {
                    vec![Action::Render]
                } else {
                    Vec::new()
                }
            }
            Action::SetFilter(q) => {
                self.set_query(q);
                vec![Action::Render]
            }
            Action::Key(k) => self.handle_key(*k),
            _ => Vec::new(),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        if area.height == 0 {
            return;
        }
        let body_h = usize::from(area.height) - 1;
        self.height = body_h;
        self.width = usize::from(area.width);
        if !self.follow {
            self.top_id = self.first_id + self.idx_of(self.top_id).min(self.max_top());
        }
        let rows = self.visible_rows(body_h, self.width);
        let body = Rect::new(area.x, area.y, area.width, area.height - 1);
        frame.render_widget(Paragraph::new(rows), body);
        let status = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
        frame.render_widget(
            Paragraph::new(self.status_line()).style(self.theme.header),
            status,
        );
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        let step = isize::try_from(WHEEL_STEP).unwrap_or(3);
        match event {
            MouseInput::ScrollUp => self.scroll_by(-step),
            MouseInput::ScrollDown => self.scroll_by(step),
            MouseInput::Click { .. } => return Vec::new(),
        }
        vec![Action::Render]
    }

    fn title(&self) -> String {
        format!("logs {}", self.cfg.title)
    }

    fn hints(&self) -> Vec<KeyHint> {
        let mut h = vec![
            KeyHint::new("f", "follow"),
            KeyHint::new("t", "timestamps"),
            KeyHint::new("T", "utc/local"),
            KeyHint::new("w", "wrap"),
            KeyHint::new("p", "source"),
            KeyHint::new("/", "search"),
            KeyHint::new("c", "clear"),
            KeyHint::new("s", "save"),
        ];
        if let Some(p) = &self.picker_hint {
            h.push(KeyHint::new("enter", p.clone()));
        }
        h
    }
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn is_clean(s: &str) -> bool {
    s.bytes().all(|b| b >= 0x20 && b != 0x7f)
}

/// Remove ANSI escape sequences (CSI, OSC, two-byte escapes) and other control
/// characters; tabs become four spaces.
pub fn strip_ansi(s: &str) -> String {
    if is_clean(s) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.next() {
                Some('[') => {
                    // CSI: parameters/intermediates until a final byte 0x40..=0x7e.
                    for n in it.by_ref() {
                        if ('\x40'..='\x7e').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    // OSC & friends: until BEL or ST (ESC \).
                    while let Some(n) = it.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            it.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A timestamp `secs` after the Unix epoch, handy for tests and fixtures.
#[doc(hidden)]
pub fn ts_from_secs(secs: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH
        .checked_add(SignedDuration::from_secs(secs))
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_testkit::render_to_string;

    fn line(src: &str, text: &str) -> LogLine {
        LogLine {
            source: src.into(),
            ts: None,
            text: text.into(),
        }
    }

    fn cfg(buffer: usize) -> LogViewConfig {
        LogViewConfig {
            title: "default/web".into(),
            namespace: "default".into(),
            pod: "web".into(),
            buffer,
            utc: true,
            ..LogViewConfig::default()
        }
    }

    fn view(buffer: usize, n: usize) -> LogView {
        let mut v = LogView::new(cfg(buffer));
        for i in 0..n {
            v.push(line("web/app", &format!("line {i}")));
        }
        v
    }

    fn key(v: &mut LogView, c: char) {
        v.handle_action(&Action::Key(Key::new(KeyCode::Char(c))));
    }

    fn special(v: &mut LogView, code: KeyCode) {
        v.handle_action(&Action::Key(Key::new(code)));
    }

    fn draw(v: &mut LogView, w: u16, h: u16) -> String {
        render_to_string(w, h, |f| v.draw(f, f.area()))
    }

    #[test]
    fn window_label_shows_and_clear_resets() {
        let mut v = view(10, 3);
        v.set_window_label("5m");
        assert!(draw(&mut v, 60, 3).contains("(5m)"));
        v.clear();
        assert!(v.is_empty());
    }

    #[test]
    fn ring_overflow_is_counted_and_shown() {
        let mut v = view(3, 10);
        assert_eq!(v.len(), 3);
        assert_eq!(v.dropped(), 7);
        assert_eq!(
            v.lines().collect::<Vec<_>>(),
            ["line 7", "line 8", "line 9"]
        );
        let s = draw(&mut v, 80, 5);
        assert!(s.contains("7 lines dropped"), "{s}");
        assert!(s.contains("line 9"), "{s}");
    }

    #[test]
    fn follow_pins_to_newest_and_up_pauses() {
        let mut v = view(100, 20);
        let s = draw(&mut v, 40, 6); // 5 body rows
        assert!(s.contains("line 19") && !s.contains("line 14"), "{s}");
        assert!(s.contains("[FOLLOW]"));
        special(&mut v, KeyCode::Up);
        assert!(!v.is_following());
        let s = draw(&mut v, 40, 6);
        assert!(s.contains("[PAUSED]") && s.contains("line 14"), "{s}");
        // New lines do not move a paused view.
        v.push(line("web/app", "line 20"));
        let s2 = draw(&mut v, 40, 6);
        assert!(!s2.contains("line 20"), "{s2}");
        // End resumes.
        special(&mut v, KeyCode::End);
        assert!(v.is_following());
        assert!(draw(&mut v, 40, 6).contains("line 20"));
        // `f` toggles.
        key(&mut v, 'f');
        assert!(!v.is_following());
        key(&mut v, 'f');
        assert!(v.is_following());
    }

    #[test]
    fn paused_view_keeps_its_content_when_lines_drop() {
        let mut v = view(10, 10);
        draw(&mut v, 40, 4);
        special(&mut v, KeyCode::Home);
        assert!(draw(&mut v, 40, 4).contains("line 0"));
        v.push(line("s", "line 10")); // drops "line 0"
        let s = draw(&mut v, 40, 4);
        assert!(s.contains("line 1") && !s.contains("line 0 "), "{s}");
    }

    #[test]
    fn wrap_and_horizontal_scroll() {
        let mut v = LogView::new(cfg(10));
        v.push(line("s", "0123456789abcdefghij"));
        let s = draw(&mut v, 10, 4);
        assert!(s.starts_with("0123456789"), "{s}");
        assert!(!s.contains("abcdefghij\n"));
        key(&mut v, 'w');
        assert!(v.is_wrapped());
        let s = draw(&mut v, 10, 4);
        let rows: Vec<&str> = s.lines().collect();
        assert_eq!(rows[0], "0123456789");
        assert_eq!(rows[1], "abcdefghij");
        key(&mut v, 'w');
        special(&mut v, KeyCode::Right);
        let s = draw(&mut v, 10, 4);
        assert!(s.starts_with("89abcdefgh"), "{s}");
        special(&mut v, KeyCode::Left);
        assert!(draw(&mut v, 10, 4).starts_with("0123456789"));
    }

    #[test]
    fn timestamps_toggle_utc() {
        let mut v = LogView::new(cfg(10));
        v.push(LogLine {
            source: "s".into(),
            ts: Some(ts_from_secs(1_700_000_000)),
            text: "hello".into(),
        });
        assert!(!draw(&mut v, 60, 3).contains("2023"));
        key(&mut v, 't');
        assert!(v.shows_time());
        let s = draw(&mut v, 60, 3);
        assert!(s.starts_with("2023-11-14 22:13:20.000 hello"), "{s}");
        assert!(s.contains("ts:utc"));
        key(&mut v, 'T');
        assert!(draw(&mut v, 60, 3).contains("ts:local"));
    }

    #[test]
    fn source_prefix_toggle() {
        let mut v = view(10, 1);
        assert!(!draw(&mut v, 40, 3).contains("[web/app]"));
        key(&mut v, 'p');
        assert!(draw(&mut v, 40, 3).starts_with("[web/app] line 0"));
    }

    #[test]
    fn search_highlights_and_navigates() {
        let mut v = LogView::new(cfg(100));
        for i in 0..30 {
            let t = if i % 10 == 5 { "ERROR boom" } else { "ok" };
            v.push(line("s", &format!("{i} {t}")));
        }
        draw(&mut v, 40, 6);
        v.handle_action(&Action::SetFilter("error".into()));
        assert_eq!(v.match_count(), 3);
        assert!(!v.is_following());
        let s = draw(&mut v, 40, 6);
        assert!(s.contains("25 ERROR boom"), "{s}");
        assert!(draw(&mut v, 100, 6).contains("/error (3)"));
        // The highlighted cells carry the match style.
        let hits = {
            let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 6)).unwrap();
            t.draw(|f| v.draw(f, f.area())).unwrap();
            let buf = t.backend().buffer().clone();
            let theme = Theme::default();
            (0..6u16)
                .flat_map(|y| (0..40u16).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    buf[(x, y)].style().bg == theme.match_current.bg
                        && buf[(x, y)].style().fg == theme.match_current.fg
                        && theme.match_current != Style::default()
                })
                .count()
        };
        assert_eq!(hits, 5, "ERROR is highlighted as the current match");
        key(&mut v, 'n');
        assert!(draw(&mut v, 40, 6).contains("5 ERROR boom")); // wrapped around
        key(&mut v, 'n');
        assert!(draw(&mut v, 40, 6).contains("15 ERROR boom"));
        key(&mut v, 'N');
        assert!(draw(&mut v, 40, 6).contains("5 ERROR boom"));
        // Smart case: an upper-case needle is case-sensitive.
        v.handle_action(&Action::SetFilter("error".into()));
        v.handle_action(&Action::SetFilter("Error".into()));
        assert_eq!(v.match_count(), 0);
        v.handle_action(&Action::SetFilter(String::new()));
        assert!(!draw(&mut v, 40, 6).contains("/Error"));
    }

    #[test]
    fn clear_empties_and_resets_dropped() {
        let mut v = view(2, 5);
        assert_eq!(v.dropped(), 3);
        key(&mut v, 'c');
        assert!(v.is_empty());
        assert_eq!(v.dropped(), 0);
        v.push(line("s", "fresh"));
        assert!(draw(&mut v, 40, 3).contains("fresh"));
    }

    #[test]
    fn save_writes_file_and_reports_path() {
        let dir = std::env::temp_dir().join(format!("k9rs-log-test-{}", std::process::id()));
        let mut c = cfg(10);
        c.save_dir = dir.clone();
        let mut v = LogView::new(c);
        v.now = || ts_from_secs(1_700_000_000);
        v.push(LogLine {
            source: "s".into(),
            ts: Some(ts_from_secs(1_700_000_000)),
            text: "saved me".into(),
        });
        let out = v.handle_action(&Action::Key(Key::new(KeyCode::Char('s'))));
        let Some(Action::Status(msg)) = out.first() else {
            panic!("{out:?}")
        };
        let path = dir.join("default_web_20231114T221320Z.log");
        assert!(msg.contains(path.to_str().unwrap()), "{msg}");
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, "2023-11-14T22:13:20Z saved me\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ansi_is_stripped() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m plain"), "red plain");
        assert_eq!(strip_ansi("a\x1b]0;title\x07b"), "ab");
        assert_eq!(
            strip_ansi("a\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\"),
            "alink"
        );
        assert_eq!(strip_ansi("tab\there\r"), "tab    here");
        let mut v = LogView::new(cfg(5));
        v.push(line("s", "\x1b[1;32mgreen\x1b[0m"));
        let s = draw(&mut v, 20, 3);
        assert!(s.starts_with("green") && !s.contains('\x1b'), "{s}");
    }

    #[test]
    fn hundred_thousand_lines_render_fast() {
        let start = std::time::Instant::now();
        let mut v = LogView::new(cfg(100_000));
        for i in 0..100_000 {
            v.push(line("s", &format!("line {i} {}", "x".repeat(200))));
        }
        v.handle_action(&Action::Key(Key::new(KeyCode::Char('w'))));
        for _ in 0..20 {
            draw(&mut v, 120, 40);
            special(&mut v, KeyCode::PageUp);
        }
        assert_eq!(v.len(), 100_000);
        assert_eq!(v.dropped(), 0);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn tick_requests_render_only_when_dirty() {
        let mut v = view(10, 1);
        assert_eq!(v.handle_action(&Action::Tick), vec![Action::Render]);
        assert!(v.handle_action(&Action::Tick).is_empty());
        v.push(line("s", "x"));
        assert_eq!(v.handle_action(&Action::Tick), vec![Action::Render]);
    }

    #[test]
    fn status_shows_connection_state() {
        let mut v = view(10, 1);
        v.set_status(LogStatus::Reconnecting { attempt: 3 });
        assert!(draw(&mut v, 100, 3).contains("reconnecting (attempt 3)"));
        v.set_status(LogStatus::Ended {
            reason: "pod is gone".into(),
        });
        assert!(draw(&mut v, 100, 3).contains("ended: pod is gone"));
    }
}
