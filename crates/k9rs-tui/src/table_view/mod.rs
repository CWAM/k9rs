//! [`TableView`]: a resource list with sorting, filtering, marks and a cursor.

mod builder;
mod columns;
mod component;
mod export;
mod filter;
mod input;
mod render;
mod selection;
mod sort;
#[cfg(test)]
mod tests;
mod update;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use k9rs_config::state::ColumnLayout;
#[cfg(doc)]
use k9rs_core::Action;
use k9rs_core::{ColumnSpec, ConnState, Gvr, ObjectKey, Timestamp};
use k9rs_filter::{FilterError, FilterSpec};
use ratatui::layout::Rect;

use crate::input::DoubleClick;
use crate::jobs::{Blocking, Executor, LatestWins};
use crate::keymap::{KeyMatcher, Keymap};
use crate::row_index::{Computed, Index};
use crate::theme::Theme;
use crate::widgets::UsageLevels;
use crate::widgets::{SortDir, SortIndicator, TableState};

/// Above this many rows, recomputing the table after a bulk data change runs on
/// a background job ([`LatestWins`]), so periodic refreshes never stall input.
pub const ASYNC_THRESHOLD: usize = 5_000;

/// Above this many rows, filtering and sorting on user request (and the first
/// fill) also run on a background job. Below it they take under 100 ms and are
/// done inline, so the result is on the very next frame: at this size a
/// keystroke of a filter costs about 35 ms (regex) to 65 ms (fuzzy) on two
/// cores, at 50 000 rows 80 to 140 ms (`cargo test --release -p k9rs-tui --lib
/// filter_latency -- --ignored --nocapture`).
pub const INTERACTIVE_THRESHOLD: usize = 20_000;

/// How a table is sorted (column name, descending), shared with whoever feeds
/// it so that it can order a partial first screen the same way.
pub type SortProbe = Arc<Mutex<Option<(String, bool)>>>;

/// A table of one resource type. Feed it [`Action::SetColumns`] and
/// [`Action::TableDelta`] for its [`Gvr`].
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent view switches, not states"
)]
pub struct TableView {
    gvr: Gvr,
    /// The state of this view's own watch.
    conn: Option<ConnState>,
    title: String,
    columns: Vec<ColumnSpec>,
    /// The rows and their display order, maintained incrementally.
    index: Index,
    filter_text: String,
    filter: FilterSpec,
    filter_error: Option<FilterError>,
    jobs: LatestWins<Computed>,
    executor: Arc<dyn Executor>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    async_threshold: usize,
    interactive_threshold: usize,
    pending_relayout: bool,
    sort: Option<SortIndicator>,
    /// Told when completed rows are hidden or shown again.
    on_hide_completed: Option<Box<dyn Fn(bool) + Send>>,
    /// Told how the table is sorted.
    sort_probe: Option<SortProbe>,
    /// Sort to apply when the columns arrive (column name, direction).
    initial_sort: Option<(String, SortDir)>,
    /// Column the cursor is on for `shift-o` and the column keys (k9s "selected
    /// column"). Always a visible column when there is one.
    selected_column: usize,
    wide: bool,
    /// The user's choice of columns, and the column indices it amounts to.
    layout: Option<ColumnLayout>,
    order: Option<Vec<usize>>,
    levels: UsageLevels,
    marks: HashSet<ObjectKey>,
    mark_anchor: Option<usize>,
    state: TableState,
    dim: bool,
    now: Timestamp,
    clock: fn() -> Timestamp,
    theme: Theme,
    keymap: Arc<Keymap>,
    matcher: KeyMatcher,
    body: Rect,
    mouse_enabled: bool,
    hide_completed: bool,
    faults_only: bool,
    /// Row and time of the last click, to tell a double click.
    clicked: DoubleClick,
    /// The filter the view was opened with by configuration.
    default_filter: Option<String>,
    /// Row to put the cursor on once it shows up (`namespace`, `name`).
    pending_selection: Option<(Option<String>, String)>,
    /// Set once rows have been drawn (logged for `K9RS_PROFILE`).
    drawn: bool,
}

impl TableView {
    /// A new, empty view for `gvr`.
    pub fn new(gvr: Gvr, keymap: Arc<Keymap>) -> Self {
        Self {
            title: gvr.resource.clone(),
            gvr,
            conn: None,
            columns: Vec::new(),
            index: Index::default(),
            filter_text: String::new(),
            filter: FilterSpec::compile(""),
            filter_error: None,
            jobs: LatestWins::new(Arc::new(Blocking)),
            executor: Arc::new(Blocking),
            wake: None,
            async_threshold: ASYNC_THRESHOLD,
            interactive_threshold: INTERACTIVE_THRESHOLD,
            pending_relayout: false,
            sort: None,
            on_hide_completed: None,
            sort_probe: None,
            initial_sort: None,
            selected_column: 0,
            wide: false,
            layout: None,
            order: None,
            levels: UsageLevels::default(),
            marks: HashSet::new(),
            mark_anchor: None,
            state: TableState::default(),
            dim: false,
            now: Timestamp::now(),
            clock: Timestamp::now,
            theme: Theme::default(),
            keymap,
            matcher: KeyMatcher::new(),
            body: Rect::default(),
            mouse_enabled: false,
            hide_completed: false,
            faults_only: false,
            clicked: DoubleClick::default(),
            default_filter: None,
            pending_selection: None,
            drawn: false,
        }
    }
}
