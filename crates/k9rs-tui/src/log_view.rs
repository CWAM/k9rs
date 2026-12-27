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
//! * JSON records (see [`crate::log_json`]) render as
//!   `<time> <LEVEL> <msg> key=value…` in pretty mode (`J` toggles raw/pretty).
//!   `L` cycles a level filter (all → warn+ → error+). In JSON mode a `/` query
//!   with `field=value` / `field~regex` clauses filters the view to matching
//!   records.
//! * Each source gets a stable colour in the `p` prefix. `P` opens a source list
//!   where `space` mutes or unmutes a source.
//! * `|` asks the binary to pipe the view's text out: it emits
//!   [`Action::Command`] with [`PIPE_COMMAND`] and does nothing else (see the
//!   item on [`PIPE_COMMAND`]).
//!
//! Keys: `t` timestamps, `T` UTC/local, `w` wrap, `p` source prefix, `P` source
//! list, `J` JSON pretty/raw, `L` level filter, `|` pipe, `f` follow, `c` clear,
//! `s` save, arrows / `j` `k` / `h` `l` / page keys to scroll.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use k9rs_core::fs::write_new_private;
use k9rs_core::text::push_visible;
use k9rs_core::{Action, Key, KeyCode, is_hidden_char};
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
use crate::log_jaq::{Wake, Worker};
use crate::log_json::{self, JsonObject, JsonQuery, Level, LevelFilter};
use crate::theme::Theme;

/// The command the `E` key of the log view sends: ask for a `jaq` expression.
pub const JAQ_COMMAND: &str = "jaq";

/// A `jaq` expression is switched off when its thread finishes no line for this
/// long while lines are waiting.
const JAQ_BUDGET: Duration = Duration::from_secs(2);
/// How long a new expression is waited for, so that a quick one applies to the
/// next frame.
const JAQ_SETTLE: Duration = Duration::from_millis(200);
/// The same for new lines, while the thread is otherwise caught up.
const JAQ_PUSH_SETTLE: Duration = Duration::from_millis(20);

/// Default ring buffer size, as in k9s (`logger.buffer`).
pub const DEFAULT_BUFFER: usize = 5000;
/// The [`Action::Command`] payload emitted by the `|` key. The binary handles it:
/// on `Command("pipe")` it takes the active view's text with
/// [`LogView::visible_text`] (`filtered = true` to respect the level, source
/// and field filters) and passes it to a command it asks the user for. The view
/// itself never runs anything.
pub const PIPE_COMMAND: &str = "pipe";

/// The [`Action::Command`] of the `a` key (also `:all-containers`): the owner
/// of the stream reads every container of the pod, or only the one before.
pub const ALL_CONTAINERS_COMMAND: &str = "all-containers";
/// Stable palette for source prefixes. See [`source_style`].
const SOURCE_PALETTE_LEN: usize = 6;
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
    /// Nothing to read yet; the message says why.
    Waiting {
        /// Human-readable reason.
        reason: String,
    },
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

/// Settings of a [`LogView`].
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent log view switches, not states"
)]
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
    /// Render JSON records in pretty form (`J` toggles). Default `true`.
    pub json_pretty: bool,
    /// Where the save key writes. Empty until the owner of the view names the
    /// screen dump directory; saving then fails instead of picking a place.
    pub save_dir: PathBuf,
    /// Keep the horizontal scroll while following (`logger.columnLock`); else
    /// new lines bring the view back to the first column, as in k9s.
    pub column_lock: bool,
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
            json_pretty: true,
            save_dir: PathBuf::new(),
            column_lock: true,
        }
    }
}

#[derive(Debug)]
struct Entry {
    source: Arc<str>,
    ts: Option<Timestamp>,
    text: String,
    /// Level of a JSON record, if it names one.
    level: Option<Level>,
    /// The parsed record, when the line is a JSON object.
    json: Option<Box<JsonObject>>,
    /// What the `jaq` expression made of the record; `None` hides the line
    /// while an expression is active.
    derived: Option<String>,
    /// A line the user put there (`m`), not one of the log.
    mark: bool,
}

/// What a mark reads as in a saved file.
const SAVED_MARK: &str = "----------------------------------------";

impl Entry {
    /// The text on screen (before the JSON pretty form) with or without a
    /// `jaq` expression.
    fn body(&self) -> &str {
        self.derived.as_deref().unwrap_or(&self.text)
    }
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
    window: Option<String>,
    query: String,
    spec: FilterSpec,
    /// The query's field clauses, if it has any (JSON mode only applies them).
    field_query: Option<JsonQuery>,
    /// Some line was a JSON record, so field clauses can mean something.
    json_seen: bool,
    level_filter: LevelFilter,
    /// The thread of the `jaq` expression in force.
    jaq: Option<Worker>,
    /// Lines sent to it that have no result yet.
    jaq_waiting: usize,
    /// When it last delivered a result, or was given its first line since.
    jaq_progress: Instant,
    /// [`JAQ_BUDGET`], shortened by tests.
    jaq_budget: Duration,
    /// Asks for a redraw when results arrive.
    wake: Option<Wake>,
    /// Why the expression was switched off.
    jaq_notice: Option<String>,
    /// Muted sources, by name. Their lines are hidden.
    muted: BTreeSet<String>,
    /// `Some(cursor)` while the source list is open.
    sources_open: Option<usize>,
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
            window: None,
            query: String::new(),
            spec: FilterSpec::default(),
            field_query: None,
            json_seen: false,
            level_filter: LevelFilter::default(),
            jaq: None,
            jaq_waiting: 0,
            jaq_progress: Instant::now(),
            jaq_budget: JAQ_BUDGET,
            wake: None,
            jaq_notice: None,
            muted: BTreeSet::new(),
            sources_open: None,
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

    /// Call `wake` (from a worker thread) when `jaq` results are ready, so the
    /// UI can redraw before the next tick. Applies to later expressions.
    pub fn set_wake(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }

    /// Replace the keymap used for navigation keys.
    pub fn set_keymap(&mut self, keymap: Arc<Keymap>) {
        self.keymap = keymap;
    }

    /// Change the title (the stream reads something else now).
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.cfg.title = title.into();
        self.dirty = true;
    }

    /// Show or hide the source prefix on each line (`p` toggles it too).
    pub fn set_show_source(&mut self, show: bool) {
        self.cfg.show_source = show;
        self.dirty = true;
    }

    /// Where `s` saves the buffer.
    pub fn set_save_dir(&mut self, dir: PathBuf) {
        self.cfg.save_dir = dir;
    }

    /// Label of the time window the stream was opened with (`tail`, `5m`, …),
    /// shown in the status line.
    pub fn set_window_label(&mut self, label: impl Into<String>) {
        self.window = Some(label.into());
        self.dirty = true;
    }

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

    /// Send the line with `id` to the `jaq` thread, if it has to see it.
    fn submit_jaq(&mut self, id: usize, entry: &Entry) {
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
    fn poll_jaq(&mut self, patience: Duration) {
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

    /// Write the buffer to `dir/<ns>_<pod>_<time>.log` and return the path.
    /// Lines carry their timestamp (RFC 3339, UTC) and, for multi-source views,
    /// their source.
    pub fn save_to(&self, dir: &Path) -> std::io::Result<PathBuf> {
        if dir.as_os_str().is_empty() {
            return Err(std::io::Error::other("no screen dump directory"));
        }
        let stamp = (self.now)().strftime("%Y%m%dT%H%M%SZ").to_string();
        let stem = format!(
            "{}_{}_{stamp}",
            file_safe_name(&self.cfg.namespace),
            file_safe_name(&self.cfg.pod)
        );
        let mut out = String::new();
        for e in &self.ring {
            if e.mark {
                out.push_str(SAVED_MARK);
                out.push('\n');
                continue;
            }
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
        // Logs often carry credentials: private, and never over what is there
        // (a second save within a second gets a number).
        let mut n = 1;
        loop {
            let name = match n {
                1 => format!("{stem}.log"),
                _ => format!("{stem}_{n}.log"),
            };
            let path = dir.join(name);
            match write_new_private(&path, out.as_bytes()) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                done => return done.map(|()| path),
            }
        }
    }

    fn intern(&mut self, s: &str) -> Arc<str> {
        if let Some(a) = self.sources.iter().find(|a| &***a == s) {
            return Arc::clone(a);
        }
        let a: Arc<str> = Arc::from(s);
        self.sources.push(Arc::clone(&a));
        a
    }

    /// Whether the field clauses of the query apply: JSON mode and a query with
    /// at least one `field=value` / `field~regex` term.
    fn field_active(&self) -> bool {
        self.cfg.json_pretty && self.json_seen && self.field_query.is_some()
    }

    /// Whether `e` matches the query. With field clauses in JSON mode, the whole
    /// query is a field query; otherwise it is the plain text query.
    fn entry_matches(&self, e: &Entry) -> bool {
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

    fn shown_idx(&self, idx: usize) -> bool {
        self.shown(&self.ring[idx])
    }

    /// A search hit that is also on screen.
    fn hit(&self, idx: usize) -> bool {
        self.shown_idx(idx) && self.entry_matches(&self.ring[idx])
    }

    /// Recompute the match count for the current query.
    fn recount(&mut self) {
        self.match_count = if self.query.is_empty() {
            0
        } else {
            self.ring.iter().filter(|e| self.entry_matches(e)).count()
        };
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
        let h = self.height.max(1);
        (0..self.ring.len())
            .rev()
            .filter(|&i| self.shown_idx(i))
            .nth(h - 1)
            .unwrap_or(0)
    }

    fn max_top(&self) -> usize {
        if self.cfg.wrap {
            (0..self.ring.len())
                .rev()
                .find(|&i| self.shown_idx(i))
                .unwrap_or(0)
        } else {
            self.follow_top()
        }
    }

    fn scroll_to_idx(&mut self, idx: usize) {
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

    fn scroll_by(&mut self, delta: isize) {
        let cur = self.top_idx();
        if delta < 0 {
            self.follow = false;
        }
        let base = if self.follow { self.max_top() } else { cur };
        self.scroll_to_idx(self.step_shown(base, delta));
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

    fn set_query(&mut self, q: &str) {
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

    /// Save the buffer and say where.
    fn save(&self) -> Vec<Action> {
        let msg = match self.save_to(&self.cfg.save_dir) {
            Ok(p) => Action::Status(format!("saved {}", p.display())),
            Err(e) => Action::Error(format!("cannot save log: {e}")),
        };
        vec![msg, Action::Render]
    }

    /// Keys while the source list is open: move, mute/unmute, close.
    fn handle_source_list_key(&mut self, cur: usize, key: Key) -> Vec<Action> {
        let last = self.sources.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('P') => self.sources_open = None,
            KeyCode::Up | KeyCode::Char('k') => self.sources_open = Some(cur.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.sources_open = Some((cur + 1).min(last)),
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(name) = self.sources.get(cur).map(ToString::to_string) {
                    let now_muted = !self.muted.contains(&name);
                    self.set_source_muted(&name, now_muted);
                }
            }
            _ => return Vec::new(),
        }
        vec![Action::Render]
    }

    fn handle_key(&mut self, key: Key) -> Vec<Action> {
        if let Some(cur) = self.sources_open {
            return self.handle_source_list_key(cur, key);
        }
        let plain = !key.ctrl && !key.alt;
        // k9s saves with `ctrl-s`; `s` does too.
        if key.ctrl && !key.alt && key.code == KeyCode::Char('s') {
            return self.save();
        }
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
                'P' => {
                    self.sources_open = Some(0);
                    true
                }
                'J' => {
                    self.cfg.json_pretty = !self.cfg.json_pretty;
                    self.recount();
                    true
                }
                'L' => {
                    self.level_filter = self.level_filter.next();
                    true
                }
                '|' => return vec![Action::Command(PIPE_COMMAND.to_owned())],
                'E' => return vec![Action::Command(JAQ_COMMAND.to_owned())],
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
                's' => return self.save(),
                'm' => {
                    self.mark();
                    true
                }
                'a' => return vec![Action::Command(ALL_CONTAINERS_COMMAND.to_owned())],
                'K' => {
                    self.cfg.column_lock = !self.cfg.column_lock;
                    let state = if self.cfg.column_lock { "on" } else { "off" };
                    return vec![
                        Action::Status(format!("column lock {state}")),
                        Action::Render,
                    ];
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

    /// The spec whose text clause is highlighted: the query's text clause in
    /// field mode, otherwise the whole query.
    fn highlight_spec(&self) -> &FilterSpec {
        match &self.field_query {
            Some(q) if self.field_active() => q.text_spec(),
            _ => &self.spec,
        }
    }

    /// Lay one entry out as styled cells (prefix + body with match highlight).
    /// The body is the raw text, or the pretty form of a JSON record.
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
            let style = source_style(&self.theme, &e.source);
            push_str(&format!("[{}] ", e.source), style, &mut cells);
        }
        let plain = Style::default();
        let body: Vec<(String, Style)> = match &e.json {
            Some(obj) if self.cfg.json_pretty => {
                let segs = log_json::pretty_segments(obj, &self.theme);
                if segs.is_empty() {
                    vec![(e.text.clone(), plain)]
                } else {
                    segs
                }
            }
            _ => vec![(e.text.clone(), plain)],
        };
        let body = match &e.derived {
            Some(out) => vec![(out.clone(), plain)],
            None => body,
        };
        let shown: String = body.iter().map(|(s, _)| s.as_str()).collect();
        let ranges = if self.query.is_empty() {
            Vec::new()
        } else {
            self.highlight_spec()
                .matches_row(&shown, &BTreeMap::new())
                .map(|m| m.ranges)
                .unwrap_or_default()
        };
        let is_current = self.current == Some(self.first_id + idx);
        let hl = if is_current {
            self.theme.match_current
        } else {
            self.theme.match_
        };
        let mut byte = 0;
        for (text, style) in &body {
            for ch in text.chars() {
                let hit = ranges.iter().any(|r| r.start <= byte && byte < r.end);
                cells.push(Cell {
                    ch,
                    width: ch.width().unwrap_or(0),
                    style: if hit { hl } else { *style },
                });
                byte += ch.len_utf8();
            }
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
                if !self.shown_idx(idx) {
                    continue;
                }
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
                if self.shown_idx(idx) {
                    rows.extend(self.entry_rows(idx, width));
                }
                idx += 1;
            }
            rows.truncate(height);
            rows
        }
    }

    /// The source list overlay: one row per source with its mute state.
    fn source_rows(&self, height: usize, cur: usize) -> Vec<Line<'static>> {
        let mut rows = vec![Line::from(Span::styled(
            "sources: space mute/unmute · esc close",
            self.theme.label,
        ))];
        if self.sources.is_empty() {
            rows.push(Line::raw("no sources yet"));
            return rows;
        }
        let avail = height.saturating_sub(1).max(1);
        let start = (cur + 1).saturating_sub(avail);
        for (i, src) in self.sources.iter().enumerate().skip(start).take(avail) {
            let mark = if self.muted.contains(&**src) {
                "[ ] "
            } else {
                "[x] "
            };
            let row = if i == cur {
                self.theme.selected
            } else {
                Style::default()
            };
            rows.push(Line::from(vec![
                Span::styled(mark, row),
                Span::styled(src.to_string(), source_style(&self.theme, src).patch(row)),
            ]));
        }
        rows
    }

    fn entry_rows(&self, idx: usize, width: usize) -> Vec<Line<'static>> {
        if self.ring[idx].mark {
            let rule = "-".repeat(width.saturating_sub(4));
            return vec![Line::from(Span::styled(rule, self.theme.label))];
        }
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
            LogStatus::Waiting { reason } => (reason.clone(), self.theme.conn_warn),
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
        let filtering = self.level_filter != LevelFilter::All
            || !self.muted.is_empty()
            || self.field_active()
            || self.jaq.is_some();
        if filtering {
            spans.push(Span::raw(format!(" showing {}", self.shown_count())));
        }
        if self.level_filter != LevelFilter::All {
            spans.push(Span::styled(
                format!(" level:{}", self.level_filter.label()),
                self.theme.value,
            ));
        }
        if !self.muted.is_empty() {
            spans.push(Span::raw(format!(" muted:{}", self.muted.len())));
        }
        if let Some(expr) = self.jaq_expr() {
            let busy = if self.jaq_waiting > 0 { " …" } else { "" };
            spans.push(Span::styled(format!(" jaq:{expr}{busy}"), self.theme.value));
        }
        if let Some(notice) = &self.jaq_notice {
            spans.push(Span::styled(format!(" {notice}"), self.theme.flash_error));
        }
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
        if self.cfg.json_pretty {
            flags.push("json");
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
        Line::from(spans)
    }
}

impl Component for LogView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::Tick => {
                self.poll_jaq(Duration::ZERO);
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
        self.poll_jaq(Duration::ZERO);
        let body_h = usize::from(area.height) - 1;
        self.height = body_h;
        self.width = usize::from(area.width);
        if !self.follow {
            self.top_id = self.first_id + self.idx_of(self.top_id).min(self.max_top());
        }
        let rows = match self.sources_open {
            Some(cur) => self.source_rows(body_h, cur),
            None => self.visible_rows(body_h, self.width),
        };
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

    fn owns_escape(&self) -> bool {
        self.sources_open.is_some()
    }

    fn title(&self) -> String {
        format!("logs {}", self.cfg.title)
    }

    fn hints(&self) -> Vec<KeyHint> {
        let h = vec![
            KeyHint::new("f", "follow"),
            KeyHint::new("t", "timestamps"),
            KeyHint::new("T", "utc/local"),
            KeyHint::new("w", "wrap"),
            KeyHint::new("p", "source"),
            KeyHint::new("P", "sources"),
            KeyHint::new("J", "json"),
            KeyHint::new("L", "level"),
            KeyHint::new("|", "pipe"),
            KeyHint::new("/", "search"),
            KeyHint::new("c", "clear"),
            KeyHint::new("s", "save"),
            KeyHint::new("m", "mark"),
            KeyHint::new("a", "all containers"),
            KeyHint::new("K", "column lock"),
        ];
        h
    }
}

/// The palette used for source prefixes, built from the theme's accent styles.
pub fn source_palette(theme: &Theme) -> [Style; SOURCE_PALETTE_LEN] {
    [
        theme.conn_ok,
        theme.conn_warn,
        theme.title_highlight,
        theme.prompt,
        theme.border_focus,
        theme.crumb,
    ]
}

/// Style of a source's prefix. The same name always gets the same palette entry
/// (FNV-1a hash of the name, so it does not change between runs).
pub fn source_style(theme: &Theme, source: &str) -> Style {
    let palette = source_palette(theme);
    let idx = usize::try_from(fnv1a(source) % SOURCE_PALETTE_LEN as u64).unwrap_or(0);
    palette[idx]
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn file_safe_name(s: &str) -> String {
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

/// No control or hidden characters: the text can be kept as it came.
fn is_clean(s: &str) -> bool {
    // Printable ASCII, most of any log, is settled byte by byte.
    s.bytes()
        .position(|b| !(b' '..=b'~').contains(&b))
        .is_none_or(|i| !s[i..].contains(|c: char| c.is_control() || is_hidden_char(c)))
}

/// Remove ANSI escape sequences (CSI, OSC, two-byte escapes) and other control
/// characters; tabs become four spaces. Bidi and zero-width characters
/// ([`is_hidden_char`]) are shown as `<U+XXXX>`.
///
/// 8-bit C1 introducers (U+009B, U+009D, …) are dropped as controls, but what
/// follows them stays as visible text: terminals rarely honour them, and
/// eating up to a terminator could hide part of the line.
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
            c if is_hidden_char(c) => push_visible(&mut out, c),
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
    fn a_jaq_expression_rewrites_and_hides_lines() {
        let line = |text: &str| LogLine {
            source: "a".into(),
            ts: None,
            text: text.into(),
        };
        let mut v = LogView::new(LogViewConfig::default());
        v.push_many([
            line(r#"{"level":"info","msg":"up"}"#),
            line("plain text"),
            line(r#"{"level":"error","msg":"down"}"#),
        ]);
        v.set_jaq(r#"select(.level == "error") | .msg"#).unwrap();
        v.poll_jaq(Duration::from_secs(10));
        assert_eq!(v.visible_text(true), "down\n");
        // New lines go through it too, and the raw buffer is untouched.
        v.push_many([line(r#"{"level":"error","msg":"again"}"#)]);
        v.poll_jaq(Duration::from_secs(10));
        assert_eq!(v.visible_text(true), "down\nagain\n");
        assert_eq!(v.visible_text(false).lines().count(), 4);
        // A bad expression is reported and changes nothing.
        assert!(v.set_jaq("nope(").is_err());
        assert_eq!(v.shown_count(), 2);
        v.set_jaq("").unwrap();
        assert_eq!(v.shown_count(), 4);
    }

    #[test]
    fn a_slow_jaq_expression_does_not_block_and_is_switched_off() {
        let numbers = (0..2000).map(|n| n.to_string()).collect::<Vec<_>>();
        let line = LogLine {
            source: "a".into(),
            ts: None,
            text: format!(r#"{{"a":[{}]}}"#, numbers.join(",")),
        };
        let mut v = LogView::new(LogViewConfig::default());
        v.push(line.clone());
        // 8e9 additions: far longer than anyone waits.
        let slow =
            ".a as $a | reduce $a[] as $x (0; reduce $a[] as $y (.; reduce $a[] as $z (.; . + 1)))";
        let started = Instant::now();
        v.set_jaq(slow).unwrap();
        // Neither new lines nor redraws wait for it.
        v.push(line);
        draw(&mut v, 80, 5);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(v.jaq_expr().is_some());
        assert_eq!(v.shown_count(), 0, "no results yet");
        v.jaq_budget = Duration::ZERO;
        v.handle_action(&Action::Tick);
        assert_eq!(v.jaq_expr(), None);
        assert_eq!(v.shown_count(), 2, "the raw lines are back");
        assert!(draw(&mut v, 80, 5).contains("too slow"));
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

    /// SEC-3: saved logs are private, and neither a file nor a symlink already
    /// at the (predictable) name is written to.
    #[cfg(unix)]
    #[test]
    fn saved_logs_are_private_and_never_written_over_or_through() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = std::env::temp_dir().join(format!("k9rs-log-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "mine").unwrap();
        symlink(&victim, dir.join("default_web_20231114T221320Z.log")).unwrap();
        let mut v = LogView::new(cfg(10));
        v.now = || ts_from_secs(1_700_000_000);
        v.push(line("s", "token=abc"));
        let first = v.save_to(&dir).unwrap();
        let second = v.save_to(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "mine");
        assert!(
            first.ends_with("default_web_20231114T221320Z_2.log"),
            "{first:?}"
        );
        assert_ne!(first, second);
        let mode = std::fs::metadata(&first).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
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
    fn c1_bidi_and_zero_width_characters_do_not_survive() {
        let out = strip_ansi("a\u{9b}31mb\u{202e}c");
        assert_eq!(out, "a31mb<U+202E>c");
        for c in [
            '\u{80}', '\u{9b}', '\u{9f}', '\u{61c}', '\u{200b}', '\u{200f}', '\u{202a}',
            '\u{202e}', '\u{2066}', '\u{2069}', '\u{feff}',
        ] {
            assert!(!is_clean(&format!("é{c}")), "{c:?}");
        }
        assert!(is_clean("héllo — 日本語 [ok]"));
        let mut v = LogView::new(cfg(5));
        v.push(line("s", "x\u{9b}y\u{202e}z"));
        assert_eq!(v.visible_text(false), "xy<U+202E>z\n");
    }

    #[test]
    fn tick_requests_render_only_when_dirty() {
        let mut v = view(10, 1);
        assert_eq!(v.handle_action(&Action::Tick), vec![Action::Render]);
        let actions = v.handle_action(&Action::Tick);
        assert!(actions.is_empty(), "{actions:?}");
        v.push(line("s", "x"));
        assert_eq!(v.handle_action(&Action::Tick), vec![Action::Render]);
    }

    #[test]
    fn status_shows_connection_state_and_time_window() {
        let mut v = view(10, 1);
        v.set_window_label("5m");
        v.set_status(LogStatus::Reconnecting { attempt: 3 });
        let s = draw(&mut v, 100, 3);
        assert!(s.contains("(5m)"), "{s}");
        assert!(s.contains("reconnecting (attempt 3)"), "{s}");
        v.set_status(LogStatus::Ended {
            reason: "pod is gone".into(),
        });
        assert!(draw(&mut v, 100, 3).contains("ended: pod is gone"));
    }

    const RECORDS: [&str; 4] = [
        r#"{"ts":"2026-12-21T10:00:00Z","level":"info","msg":"listening","port":8080}"#,
        r#"{"time":"2026-12-21T10:00:01Z","lvl":"warn","message":"slow request","latency_ms":912}"#,
        r#"{"@timestamp":"2026-12-21T10:00:02Z","log":{"level":"error"},"msg":"db down","req":{"id":"abc"}}"#,
        "plain text line that is not JSON",
    ];

    fn json_view() -> LogView {
        let mut v = LogView::new(cfg(100));
        for r in RECORDS {
            v.push(line("web/app", r));
        }
        v
    }

    #[test]
    fn json_records_render_pretty_and_plain_lines_stay_raw() {
        let mut v = json_view();
        let s = draw(&mut v, 100, 6);
        assert!(
            s.contains("2026-12-21T10:00:00Z INFO  listening port=8080"),
            "{s}"
        );
        assert!(s.contains("plain text line that is not JSON"), "{s}");
        assert!(!s.contains(r#"{"ts""#) && !s.contains(r#""msg""#), "{s}");
        assert!(s.contains("[json]"), "{s}");
        key(&mut v, 'J');
        let raw = draw(&mut v, 100, 6);
        assert!(raw.contains(r#"{"ts":"2026-12-21T10:00:00Z""#), "{raw}");
        assert!(!raw.contains("[json]"));
        key(&mut v, 'J');
        assert!(draw(&mut v, 100, 6).contains("listening port=8080"));
    }

    #[test]
    fn level_filter_cycles_and_hides_lower_levels() {
        let mut v = json_view();
        key(&mut v, 'L');
        assert_eq!(v.level_filter(), LevelFilter::WarnUp);
        let s = draw(&mut v, 100, 6);
        assert!(!s.contains("listening"), "{s}");
        assert!(s.contains("slow request") && s.contains("db down"), "{s}");
        assert!(s.contains("level:warn+"), "{s}");
        assert!(s.contains("plain text line"), "unlevelled lines stay: {s}");
        key(&mut v, 'L');
        let s = draw(&mut v, 100, 6);
        assert!(!s.contains("slow request") && s.contains("db down"), "{s}");
        key(&mut v, 'L');
        assert!(draw(&mut v, 100, 6).contains("listening"));
    }

    #[test]
    fn field_query_filters_json_records() {
        let mut v = json_view();
        v.handle_action(&Action::SetFilter("req.id=ABC".into()));
        assert_eq!(v.match_count(), 1);
        assert_eq!(v.shown_count(), 1);
        let s = draw(&mut v, 100, 6);
        assert!(s.contains("db down") && !s.contains("listening"), "{s}");
        // Regex clause plus a text clause. Field names are exact: the slow
        // record uses `message`, not `msg`, so only the db record matches here.
        v.handle_action(&Action::SetFilter("msg~down|slow".into()));
        assert_eq!(v.shown_count(), 1);
        v.handle_action(&Action::SetFilter("message~slow latency_ms~^9".into()));
        assert_eq!(v.shown_count(), 1);
        v.handle_action(&Action::SetFilter("message~slow db".into()));
        assert_eq!(v.shown_count(), 0, "text clause must also hold");
        // Raw mode ignores field clauses: nothing is hidden by them.
        key(&mut v, 'J');
        v.handle_action(&Action::SetFilter("req.id=abc".into()));
        assert_eq!(v.shown_count(), 4);
        key(&mut v, 'J');
        assert_eq!(v.shown_count(), 1);
        v.handle_action(&Action::SetFilter(String::new()));
        assert_eq!(v.shown_count(), 4);
    }

    #[test]
    fn the_source_prefix_toggles_and_is_coloured_by_source() {
        let theme = Theme::default();
        // Different names spread over the palette (not all one colour).
        let distinct: std::collections::BTreeSet<String> = (0..24)
            .map(|i| format!("{:?}", source_style(&theme, &format!("pod-{i}/c"))))
            .collect();
        assert!(distinct.len() > 1, "{distinct:?}");
        let mut v = view(10, 1);
        assert!(!draw(&mut v, 40, 3).contains("[web/app]"));
        key(&mut v, 'p');
        assert!(draw(&mut v, 40, 3).starts_with("[web/app] line 0"));
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 3)).unwrap();
        t.draw(|f| v.draw(f, f.area())).unwrap();
        let buf = t.backend().buffer().clone();
        assert_eq!(buf[(0, 0)].style().fg, source_style(&theme, "web/app").fg);
    }

    #[test]
    fn muting_a_source_hides_its_lines_and_the_list_toggles_it() {
        let mut v = LogView::new(cfg(10));
        v.push(line("web/app", "from web"));
        v.push(line("db/app", "from db"));
        // `P` opens the list; the first source is under the cursor.
        key(&mut v, 'P');
        let s = draw(&mut v, 60, 4);
        assert!(s.contains("[x] web/app") && s.contains("[x] db/app"), "{s}");
        // space mutes web/app, then j moves to db/app and esc closes the list.
        special(&mut v, KeyCode::Char(' '));
        special(&mut v, KeyCode::Down);
        special(&mut v, KeyCode::Esc);
        let s = draw(&mut v, 60, 4);
        assert!(!s.contains("from web") && s.contains("from db"), "{s}");
        assert!(s.contains("muted:1"), "{s}");
        assert_eq!(v.visible_text(true), "from db\n");
        assert_eq!(v.visible_text(false), "from web\nfrom db\n");
        // Unmute through the API.
        assert!(!v.set_source_muted("web/app", false));
        assert!(draw(&mut v, 60, 4).contains("from web"));
    }

    #[test]
    fn pipe_key_emits_command_and_visible_text_respects_filters() {
        let mut v = json_view();
        let out = v.handle_action(&Action::Key(Key::new(KeyCode::Char('|'))));
        assert_eq!(out, vec![Action::Command(PIPE_COMMAND.into())]);
        key(&mut v, 'L');
        key(&mut v, 'L');
        let filtered = v.visible_text(true);
        assert_eq!(filtered.lines().count(), 2, "{filtered}");
        assert!(filtered.contains("db down") && !filtered.contains("listening"));
        assert!(v.visible_text(false).contains("listening"));
    }

    #[test]
    fn a_query_with_an_equals_sign_is_text_not_labels() {
        let mut v = view(100, 0);
        v.push(line("p", "starting app=web ok"));
        v.push(line("p", "unrelated"));
        v.set_query("app=web");
        assert_eq!(v.match_count(), 1);
        v.set_query("!app=web");
        assert_eq!(v.match_count(), 1);
        v.set_query("-l app=web");
        assert_eq!(v.match_count(), 0);
    }

    #[test]
    fn scrolling_steps_over_hidden_lines() {
        let mut v = view(100, 0);
        for i in 0..40 {
            let src = if i % 2 == 0 { "a" } else { "b" };
            v.push(line(src, &format!("line-{i:02}")));
        }
        v.set_source_muted("b", true);
        let top = |v: &mut LogView| draw(v, 60, 12).lines().next().unwrap().to_owned();
        let pinned = top(&mut v);
        // Each key press moves by one shown line, not by one hidden one.
        let number = |s: &str| s.trim_end()[5..].parse::<u32>().unwrap();
        for step in 1..=2 {
            special(&mut v, KeyCode::Up);
            assert_eq!(number(&top(&mut v)), number(&pinned) - 2 * step);
        }
        for _ in 0..30 {
            special(&mut v, KeyCode::Down);
        }
        assert!(draw(&mut v, 60, 12).contains("line-38"));
    }

    #[test]
    fn a_mark_survives_filters_and_is_saved_but_not_piped() {
        let mut v = view(100, 0);
        v.push(line("a", "before"));
        key(&mut v, 'm');
        v.push(line("a", "after"));
        v.set_source_muted("a", true);
        assert_eq!(v.shown_count(), 1);
        assert!(draw(&mut v, 20, 5).contains("----------------"));
        v.set_source_muted("a", false);
        assert_eq!(v.visible_text(true), "before\nafter\n");
        let dir = std::env::temp_dir().join(format!("k9rs-mark-test-{}", std::process::id()));
        let saved = std::fs::read_to_string(v.save_to(&dir).unwrap()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            saved.contains(&format!("before\n{SAVED_MARK}\n")),
            "{saved}"
        );
    }

    #[test]
    fn shift_k_toggles_the_column_lock() {
        let mut v = view(10, 0);
        let locked = v.cfg.column_lock;
        key(&mut v, 'K');
        assert_eq!(v.cfg.column_lock, !locked);
    }

    #[test]
    fn new_lines_reset_the_column_unless_it_is_locked() {
        for (locked, expected) in [(true, HSCROLL_STEP), (false, 0)] {
            let mut c = cfg(10);
            c.column_lock = locked;
            let mut v = LogView::new(c);
            v.push(line("web/app", "a long line"));
            key(&mut v, 'l');
            assert_eq!(v.hscroll, HSCROLL_STEP);
            v.push(line("web/app", "another"));
            assert_eq!(v.hscroll, expected, "locked: {locked}");
        }
    }
}
