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

mod buffer;
mod component;
mod ingest;
mod jaq;
mod keys;
mod render;
mod save;
mod scroll;
mod search;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::Timestamp;
#[cfg(doc)]
use k9rs_core::Action;
use k9rs_filter::FilterSpec;

pub use ingest::{strip_ansi, ts_from_secs};
use jaq::JAQ_BUDGET;
pub use render::{source_palette, source_style};

use crate::keymap::{KeyMatcher, Keymap};
use crate::log_jaq::{Wake, Worker};
use crate::log_json::{JsonObject, JsonQuery, Level, LevelFilter};
use crate::theme::Theme;

/// The command the `E` key of the log view sends: ask for a `jaq` expression.
pub const JAQ_COMMAND: &str = "jaq";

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

impl Entry {
    /// The text on screen (before the JSON pretty form) with or without a
    /// `jaq` expression.
    fn body(&self) -> &str {
        self.derived.as_deref().unwrap_or(&self.text)
    }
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

    /// Update the connection state.
    pub fn set_status(&mut self, status: LogStatus) {
        self.status = status;
        self.dirty = true;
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
}
