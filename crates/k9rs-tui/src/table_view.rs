//! [`TableView`]: a resource list with sorting, filtering, marks and a cursor.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use k9rs_config::state::ColumnLayout;
use k9rs_core::{Action, ColumnSpec, ConnState, Delta, Gvr, Key, ObjectKey, Row, Timestamp};
use k9rs_filter::{FilterError, FilterSpec};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::component::{Component, KeyHint, Selection};
use crate::input::DoubleClick;
use crate::input::MouseInput;
use crate::jobs::{Blocking, Executor, LatestWins};
use crate::keymap::{KeyMatcher, Keymap, Lookup, ids};
use crate::row_index::{Computed, Index, Spec};
use crate::theme::Theme;
use crate::widgets::UsageLevels;
use crate::widgets::{
    CellHighlight, ResourceTable, RowRef, RowSource, SortDir, SortIndicator, TableState,
};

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

/// Rows per wheel notch.
const WHEEL_STEP: isize = 3;

struct View<'a> {
    shown: &'a Index,
    marks: &'a HashSet<ObjectKey>,
    highlights: &'a HashMap<usize, Vec<CellHighlight>>,
}

impl RowSource for View<'_> {
    fn len(&self) -> usize {
        self.shown.len()
    }
    fn get(&self, i: usize) -> Option<RowRef<'_>> {
        let row = self.shown.row(i)?;
        Some(RowRef {
            row,
            marked: !self.marks.is_empty() && self.marks.contains(&row.key),
            highlights: self.highlights.get(&i).map_or(&[], Vec::as_slice),
        })
    }
}

/// How a table is sorted (column name, descending), shared with whoever feeds
/// it so that it can order a partial first screen the same way.
pub type SortProbe = Arc<Mutex<Option<(String, bool)>>>;

/// A table of one resource type. Feed it [`Action::SetColumns`] and
/// [`Action::TableDelta`] for its [`Gvr`].
#[allow(clippy::struct_excessive_bools)]
pub struct TableView {
    gvr: Gvr,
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

    /// Set the title shown in the breadcrumbs and frame (default: the resource
    /// name), e.g. `pods(kube-system)`.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Colour usage percentages at these levels (`k9s.thresholds`).
    #[must_use]
    pub fn with_levels(mut self, levels: UsageLevels) -> Self {
        self.levels = levels;
        self
    }

    /// Change the title after construction.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    /// Open with completed pods hidden (`shift-h`).
    #[must_use]
    pub fn with_hide_completed(mut self, hide: bool) -> Self {
        self.hide_completed = hide;
        self
    }

    /// Call `f` when the user hides or shows completed pods.
    #[must_use]
    pub fn on_hide_completed(mut self, f: impl Fn(bool) + Send + 'static) -> Self {
        self.on_hide_completed = Some(Box::new(f));
        self
    }

    /// Show these columns, in this order.
    #[must_use]
    pub fn with_column_layout(mut self, layout: Option<ColumnLayout>) -> Self {
        self.layout = layout;
        self
    }

    /// Work out [`Self::order`] from the layout and the columns there are.
    fn apply_layout(&mut self) {
        self.order = self.layout.as_ref().map(|layout| {
            let mut order: Vec<usize> = layout
                .shown
                .iter()
                .filter_map(|n| self.column_named(n))
                .collect();
            let listed = |name: &str| {
                let mut all = layout.shown.iter().chain(&layout.hidden);
                all.any(|n| n.eq_ignore_ascii_case(name))
            };
            // Columns the layout does not know keep their default.
            order.extend(
                (0..self.columns.len())
                    .filter(|&i| !self.columns[i].wide && !listed(&self.columns[i].name)),
            );
            if order.is_empty() && !self.columns.is_empty() {
                order.push(self.name_column());
            }
            order
        });
    }

    /// Keep `probe` up to date with the sort column and direction.
    #[must_use]
    pub fn with_sort_probe(mut self, probe: SortProbe) -> Self {
        self.sort_probe = Some(probe);
        self
    }

    fn publish_sort(&self) {
        let Some(probe) = &self.sort_probe else {
            return;
        };
        let sort = self.sort.and_then(|s| {
            let column = self.columns.get(s.column)?;
            Some((column.name.clone(), s.dir == SortDir::Desc))
        });
        if sort.is_some() {
            *probe.lock().unwrap_or_else(PoisonError::into_inner) = sort;
        }
    }

    /// Sort by the column named `column` once the columns are known;
    /// `newest_first` puts the latest timestamps (youngest ages) on top.
    #[must_use]
    pub fn with_sort(mut self, column: impl Into<String>, newest_first: bool) -> Self {
        let dir = if newest_first {
            SortDir::Desc
        } else {
            SortDir::Asc
        };
        self.initial_sort = Some((column.into(), dir));
        self
    }

    /// Open with this filter already set (an unparsable one is ignored).
    /// `is_default` marks it in the title as coming from the configuration.
    #[must_use]
    pub fn with_filter(mut self, text: &str, is_default: bool) -> Self {
        if let Ok(spec) = FilterSpec::parse(text) {
            self.filter = spec;
            text.clone_into(&mut self.filter_text);
            self.default_filter = is_default.then(|| text.to_owned());
        }
        self
    }

    /// Put the cursor on this object as soon as its row arrives (unless the
    /// user moves first).
    #[must_use]
    pub fn with_selection(mut self, namespace: Option<String>, name: String) -> Self {
        self.pending_selection = Some((namespace, name));
        self
    }

    /// Are completed pods hidden?
    pub fn hides_completed(&self) -> bool {
        self.hide_completed
    }

    fn hidden_status(&self) -> Option<usize> {
        self.hide_completed
            .then(|| self.column_named("STATUS"))
            .flatten()
    }

    /// Replace the theme.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Replace the clock read on every `Tick` (tests, replays).
    pub fn with_clock(mut self, clock: fn() -> Timestamp) -> Self {
        self.clock = clock;
        self
    }

    /// Run large filter/sort jobs on `executor` (default: tokio's blocking pool).
    pub fn with_executor(mut self, executor: Arc<dyn Executor>) -> Self {
        self.executor = executor;
        self.rebuild_jobs();
        self
    }

    /// Row count above which every filter and sort leaves the render path
    /// (defaults: [`ASYNC_THRESHOLD`], [`INTERACTIVE_THRESHOLD`]).
    pub fn with_async_threshold(mut self, rows: usize) -> Self {
        self.async_threshold = rows;
        self.interactive_threshold = rows;
        self
    }

    /// Called from the worker thread when a background result is ready; typically
    /// sends `Action::Render`. Without it the result is picked up on the next
    /// `Tick` or draw.
    pub fn with_wake(mut self, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.wake = Some(wake);
        self.rebuild_jobs();
        self
    }

    fn rebuild_jobs(&mut self) {
        let mut jobs = LatestWins::new(Arc::clone(&self.executor));
        if let Some(w) = &self.wake {
            jobs = jobs.with_wake(Arc::clone(w));
        }
        self.jobs = jobs;
    }

    /// The error from the last `SetFilter`, if its text did not parse. While it
    /// is set the previous valid filter stays in effect.
    pub fn filter_error(&self) -> Option<&FilterError> {
        self.filter_error.as_ref()
    }

    /// Is a background filter/sort job in flight?
    pub fn is_busy(&self) -> bool {
        self.jobs.is_pending()
    }

    /// Override the clock used to render ages (tests).
    pub fn with_now(mut self, now: Timestamp) -> Self {
        self.now = now;
        self
    }

    /// Honour mouse clicks and wheel (the app also has to enable capture).
    pub fn with_mouse(mut self, on: bool) -> Self {
        self.mouse_enabled = on;
        self
    }

    /// The resource this view shows.
    pub fn gvr(&self) -> &Gvr {
        &self.gvr
    }

    /// Number of rows after filtering.
    pub fn visible_len(&self) -> usize {
        self.index.len()
    }

    /// Index of the cursor in the visible rows.
    pub fn cursor(&self) -> usize {
        self.state.selected()
    }

    /// The row under the cursor.
    pub fn selected(&self) -> Option<&Row> {
        self.index.row(self.state.selected())
    }

    /// Key of the row under the cursor.
    pub fn selected_key(&self) -> Option<&ObjectKey> {
        self.selected().map(|r| &r.key)
    }

    /// Marked rows that are currently visible, in display order.
    pub fn marked_keys(&self) -> Vec<&ObjectKey> {
        if self.marks.is_empty() {
            return Vec::new();
        }
        self.index
            .rows()
            .map(|r| &r.key)
            .filter(|k| self.marks.contains(*k))
            .collect()
    }

    /// `(column name, displayed text)` of the cursor row, for every column.
    pub fn selected_cells(&self) -> Vec<(String, String)> {
        let Some(row) = self.selected() else {
            return Vec::new();
        };
        self.columns
            .iter()
            .zip(&row.cells)
            .map(|(c, v)| (c.name.clone(), v.display(self.now)))
            .collect()
    }

    /// Marked rows (keys).
    pub fn marked(&self) -> &HashSet<ObjectKey> {
        &self.marks
    }

    /// Current sort column and direction.
    pub fn sort(&self) -> Option<(usize, SortDir)> {
        self.sort.map(|s| (s.column, s.dir))
    }

    /// Current filter text.
    pub fn filter_text(&self) -> &str {
        &self.filter_text
    }

    /// Whether wide columns are shown.
    pub fn is_wide(&self) -> bool {
        self.wide
    }

    /// Names of the visible rows in display order (handy for tests and status).
    pub fn visible_names(&self) -> Vec<&str> {
        self.index.rows().map(|r| r.key.name.as_str()).collect()
    }

    fn name_column(&self) -> usize {
        self.column_named("NAME").unwrap_or(0)
    }

    fn column_named(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn sort_key(&self) -> (usize, bool) {
        self.sort.map_or((self.name_column(), false), |s| {
            (s.column, s.dir == SortDir::Desc)
        })
    }

    fn spec(&self) -> Spec {
        let (column, desc) = self.sort_key();
        Spec {
            column,
            desc,
            filter: self.filter.clone(),
            hidden_status: self.hidden_status(),
            faults_only: self.faults_only,
            now: self.now,
        }
    }

    /// Recompute after the user changed the sort, the filter or the columns.
    fn rebuild(&mut self, relayout: bool) {
        self.recompute(relayout, self.interactive_threshold);
    }

    /// Recompute the filtered and sorted rows. Up to `inline_limit` rows this
    /// happens here; above it a latest-wins job runs and the old rows stay on
    /// screen until it lands (see [`Self::poll_jobs`]).
    fn recompute(&mut self, relayout: bool, inline_limit: usize) {
        let selected = self.cursor_anchor();
        let large = self.index.total() > inline_limit;
        let task = self.index.task(self.spec(), large);
        if large {
            self.pending_relayout |= relayout;
            self.jobs.submit(move || task.run());
        } else {
            self.jobs.cancel();
            self.index.install(task.run());
            self.settle(selected, relayout);
        }
    }

    /// Take a finished background result, if any. Returns whether the view changed.
    fn poll_jobs(&mut self) -> bool {
        let Some(computed) = self.jobs.poll() else {
            return false;
        };
        let selected = self.cursor_anchor();
        let outdated = self.index.install(computed);
        let relayout = std::mem::take(&mut self.pending_relayout);
        self.settle(selected, relayout);
        if outdated {
            // Bulk changes arrived while computing: show this result, go again.
            self.recompute(relayout, self.async_threshold);
        }
        true
    }

    fn cursor_anchor(&self) -> (Option<ObjectKey>, usize) {
        let at = self.state.selected();
        (self.selected_key().cloned(), at)
    }

    /// After the rows changed: keep the cursor on the same object if it
    /// survived, else at the same index clamped into range.
    fn settle(&mut self, (key, at): (Option<ObjectKey>, usize), relayout: bool) {
        let pos = key.and_then(|k| self.index.position(&k));
        self.state.select(pos.unwrap_or(at), self.index.len());
        let wanted = self.pending_selection.as_ref().and_then(|(ns, name)| {
            self.index
                .rows()
                .position(|r| r.key.namespace == *ns && r.key.name == *name)
        });
        if let Some(i) = wanted {
            self.state.select(i, self.index.len());
            self.pending_selection = None;
        }
        self.mark_anchor = None;
        if relayout {
            self.relayout();
        }
    }

    fn apply_delta(&mut self, delta: &Delta) {
        let selected = self.cursor_anchor();
        // With nothing on screen there is nothing to keep showing meanwhile.
        let empty = self.index.total() == 0;
        let gone: Vec<&ObjectKey> = match delta {
            Delta::Delete(keys) => keys.iter().collect(),
            _ => Vec::new(),
        };
        let applied = self.index.apply(delta, self.jobs.is_pending());
        for k in gone {
            self.marks.remove(k);
        }
        if matches!(delta, Delta::Reset(_)) {
            self.marks.retain(|k| self.index.contains(k));
        }
        match applied {
            crate::row_index::Applied::InPlace => self.settle(selected, true),
            crate::row_index::Applied::Rebuild => {
                let limit = if empty {
                    self.interactive_threshold
                } else {
                    self.async_threshold
                };
                self.recompute(true, limit);
            }
            crate::row_index::Applied::Deferred => self.pending_relayout = true,
        }
    }

    fn relayout(&mut self) {
        let empty = HashMap::new();
        let view = View {
            shown: &self.index,
            marks: &self.marks,
            highlights: &empty,
        };
        self.state.relayout(&self.columns, &view, self.now);
    }

    fn set_sort_column(&mut self, name: &str) -> Vec<Action> {
        let Some(col) = self.column_named(name) else {
            return vec![Action::Status(format!("no {name} column"))];
        };
        self.sort_by_column(col)
    }

    /// Sort by column `col`: ascending, or flipped when it is already the sort
    /// column (k9s `SortSelectedColumn`). The cursor moves onto that column.
    fn sort_by_column(&mut self, col: usize) -> Vec<Action> {
        if col >= self.columns.len() {
            return Vec::new();
        }
        let dir = match self.sort {
            Some(s) if s.column == col => s.dir.flip(),
            _ => SortDir::Asc,
        };
        self.sort = Some(SortIndicator { column: col, dir });
        self.selected_column = col;
        self.publish_sort();
        self.rebuild(false);
        Vec::new()
    }

    /// Indices of the columns on screen: wide columns only in wide mode.
    fn visible_columns(&self) -> Vec<usize> {
        if let Some(order) = &self.order {
            return order.clone();
        }
        self.columns
            .iter()
            .enumerate()
            .filter(|(_, c)| self.wide || !c.wide)
            .map(|(i, _)| i)
            .collect()
    }

    /// Keep the column cursor on a visible column: the current one if still
    /// shown, else the sort column, else NAME, else the first visible one.
    fn fix_selected_column(&mut self) {
        let visible = self.visible_columns();
        if visible.contains(&self.selected_column) {
            return;
        }
        let candidates = [self.sort.map(|s| s.column), Some(self.name_column())];
        self.selected_column = candidates
            .into_iter()
            .flatten()
            .find(|c| visible.contains(c))
            .or_else(|| visible.first().copied())
            .unwrap_or(0);
    }

    /// Move the column cursor to the previous or next visible column, wrapping
    /// at either end (k9s `SelectPrevColumn`/`SelectNextColumn`).
    fn move_selected_column(&mut self, step: isize) -> Vec<Action> {
        let visible = self.visible_columns();
        let Some(pos) = visible.iter().position(|&c| c == self.selected_column) else {
            self.fix_selected_column();
            return Vec::new();
        };
        let len = isize::try_from(visible.len()).unwrap_or(isize::MAX);
        let next = isize::try_from(pos).unwrap_or(0) + step;
        let idx = usize::try_from(next.rem_euclid(len)).unwrap_or(0);
        self.selected_column = visible[idx];
        let name = self.columns[self.selected_column].name.clone();
        vec![Action::Status(format!("column {name}"))]
    }

    fn toggle_mark(&mut self) {
        let idx = self.state.selected();
        if let Some(k) = self.index.row(idx).map(|r| r.key.clone()) {
            if !self.marks.remove(&k) {
                self.marks.insert(k);
            }
            self.mark_anchor = Some(idx);
        }
    }

    fn mark_range(&mut self) {
        let cur = self.state.selected();
        let anchor = self.mark_anchor.unwrap_or(cur);
        let (a, b) = (anchor.min(cur), anchor.max(cur));
        for r in self.index.rows().skip(a).take(b + 1 - a) {
            self.marks.insert(r.key.clone());
        }
        self.mark_anchor = Some(cur);
    }

    fn do_action(&mut self, id: &str) -> Vec<Action> {
        let len = self.index.len();
        let page = isize::try_from(self.state.page_size()).unwrap_or(isize::MAX);
        match id {
            ids::UP => self.state.move_by(-1, len),
            ids::DOWN => self.state.move_by(1, len),
            ids::TOP => self.state.select(0, len),
            ids::BOTTOM => self.state.select(len.saturating_sub(1), len),
            ids::PAGE_UP => self.state.move_by(-page, len),
            ids::PAGE_DOWN => self.state.move_by(page, len),
            ids::HALF_UP => self.state.move_by(-(page / 2).max(1), len),
            ids::HALF_DOWN => self.state.move_by((page / 2).max(1), len),
            ids::MARK => self.toggle_mark(),
            ids::MARK_RANGE => self.mark_range(),
            ids::MARK_CLEAR => {
                self.marks.clear();
                self.mark_anchor = None;
            }
            ids::TOGGLE_WIDE => {
                self.wide = !self.wide;
                self.fix_selected_column();
            }
            ids::HIDE_COMPLETED if self.gvr.resource == "pods" => {
                self.hide_completed = !self.hide_completed;
                if let Some(f) = &self.on_hide_completed {
                    f(self.hide_completed);
                }
                self.rebuild(false);
            }
            ids::FAULTS => {
                self.faults_only = !self.faults_only;
                self.rebuild(false);
            }
            ids::SORT_NAME => return self.set_sort_column("NAME"),
            ids::SORT_AGE => return self.set_sort_column("AGE"),
            ids::SORT_STATUS => return self.set_sort_column("STATUS"),
            ids::SORT_SELECTED => return self.sort_by_column(self.selected_column),
            ids::COLUMN_PREV => return self.move_selected_column(-1),
            ids::COLUMN_NEXT => return self.move_selected_column(1),
            ids::ENTER => {
                return self
                    .selected_key()
                    .map_or_else(Vec::new, |k| vec![Action::Select(k.clone())]);
            }
            _ => return Vec::new(),
        }
        vec![Action::Render]
    }

    fn on_key(&mut self, key: Key) -> Vec<Action> {
        match self.matcher.feed(&self.keymap, key) {
            Lookup::Action(id) => {
                // The user is driving now: do not move the cursor later.
                self.pending_selection = None;
                self.do_action(&id)
            }
            Lookup::Pending => Vec::new(),
            // Not ours: pass it up so the application can look it up in the
            // action table (delete, scale, plugins, ...).
            Lookup::None => vec![Action::Key(key)],
        }
    }

    #[cfg(test)]
    fn window_highlights_for_test(&self) -> HashMap<usize, Vec<CellHighlight>> {
        self.window_highlights()
    }

    /// Highlights for the rows in the viewport.
    ///
    /// The filter matches the row's *joined* text (cells separated by one space),
    /// so regexes and fuzzy patterns can span cells. Each returned byte range is
    /// then split back into per-cell [`CellHighlight`]s; a range that covers a
    /// separator simply skips it. Label-only and inverse filters highlight nothing.
    fn window_highlights(&self) -> HashMap<usize, Vec<CellHighlight>> {
        let mut out = HashMap::new();
        if self.filter.is_empty() {
            return out;
        }
        let end = (self.state.offset() + self.state.page_size()).min(self.index.len());
        for i in self.state.offset()..end {
            let Some(row) = self.index.row(i) else {
                continue;
            };
            let cells: Vec<String> = row.cells.iter().map(|c| c.display(self.now)).collect();
            let joined = cells.join(" ");
            let Some(m) = self.filter.matches_row(&joined, &row.labels) else {
                continue;
            };
            let mut hl = Vec::new();
            let mut start = 0usize;
            for (column, cell) in cells.iter().enumerate() {
                let end = start + cell.len();
                for r in &m.ranges {
                    let (a, b) = (r.start.max(start), r.end.min(end));
                    if a < b {
                        hl.push(CellHighlight {
                            column,
                            range: a - start..b - start,
                        });
                    }
                }
                start = end + 1;
            }
            if !hl.is_empty() {
                out.insert(i, hl);
            }
        }
        out
    }
}

/// Append one RFC 4180 record.
fn csv_line(out: &mut String, fields: impl Iterator<Item = String>) {
    for (i, f) in fields.enumerate() {
        if i > 0 {
            out.push(',');
        }
        if f.contains([',', '"', '\n', '\r']) {
            out.push('"');
            out.push_str(&f.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(&f);
        }
    }
    out.push('\n');
}

impl Component for TableView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::SetColumns(gvr, cols) if *gvr == self.gvr => {
                self.columns.clone_from(cols);
                self.apply_layout();
                if self.sort.is_some_and(|s| s.column >= cols.len()) {
                    self.sort = None;
                }
                if self.sort.is_none()
                    && let Some((name, dir)) = &self.initial_sort
                    && let Some(column) = cols.iter().position(|c| c.name == *name)
                {
                    self.sort = Some(SortIndicator { column, dir: *dir });
                }
                if self.sort.is_none() {
                    self.sort = Some(SortIndicator {
                        column: self.name_column(),
                        dir: SortDir::Asc,
                    });
                }
                self.publish_sort();
                // The cursor starts on the sort column, as in k9s.
                self.selected_column = self.sort.map_or(self.name_column(), |s| s.column);
                self.fix_selected_column();
                self.rebuild(true);
                vec![Action::Render]
            }
            Action::TableDelta(gvr, delta) if *gvr == self.gvr => {
                self.apply_delta(delta);
                vec![Action::Render]
            }
            Action::SetFilter(text) => {
                self.filter_text.clone_from(text);
                match FilterSpec::parse(text) {
                    Ok(spec) => {
                        self.filter = spec;
                        self.filter_error = None;
                        self.rebuild(false);
                        vec![Action::Render]
                    }
                    Err(e) => {
                        // Keep the last valid filter so the table does not blank
                        // while a selector is half typed.
                        let msg = format!("filter: {e}");
                        self.filter_error = Some(e);
                        vec![Action::Error(msg), Action::Render]
                    }
                }
            }
            Action::ConnState(c) => {
                self.dim = matches!(c, ConnState::Reconnecting { .. } | ConnState::Stale { .. });
                vec![Action::Render]
            }
            Action::Tick => {
                self.now = (self.clock)();
                self.poll_jobs();
                // AGE text grows ("59s" -> "1m10s"): widen the column if needed.
                let view = View {
                    shown: &self.index,
                    marks: &self.marks,
                    highlights: &HashMap::new(),
                };
                self.state.grow_time_columns(&self.columns, &view, self.now);
                vec![Action::Render]
            }
            Action::Key(k) => self.on_key(*k),
            _ => Vec::new(),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.body = area;
        self.poll_jobs();
        frame.buffer_mut().set_style(area, self.theme.body);
        // Settle the viewport first so we only highlight rows that are drawn.
        self.state
            .fit_viewport(usize::from(area.height.saturating_sub(1)), self.index.len());
        let highlights = self.window_highlights();
        let view = View {
            shown: &self.index,
            marks: &self.marks,
            highlights: &highlights,
        };
        let widget = ResourceTable::new(&self.columns, &view, &self.theme, self.now)
            .wide(self.wide)
            .order(self.order.as_deref())
            .sorted_by(self.sort)
            .levels(self.levels)
            .dim(self.dim);
        frame.render_stateful_widget(widget, area, &mut self.state);
        if !self.drawn && self.index.len() > 0 {
            self.drawn = true;
            tracing::debug!(
                target: "profile",
                gvr = %self.gvr,
                rows = self.index.len(),
                at_us = Timestamp::now().as_microsecond(),
                "first rows drawn"
            );
        }
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        if !self.mouse_enabled {
            return Vec::new();
        }
        let len = self.index.len();
        match *event {
            MouseInput::ScrollUp => self.state.scroll_by(-WHEEL_STEP, len),
            MouseInput::ScrollDown => self.state.scroll_by(WHEEL_STEP, len),
            MouseInput::Click { col, row } => {
                let b = self.body;
                if col < b.x || col >= b.right() || row <= b.y || row >= b.bottom() {
                    return Vec::new();
                }
                let idx = self.state.offset() + usize::from(row - b.y - 1);
                if idx < len {
                    self.state.select(idx, len);
                    // A second click on the same row is Enter (k9s #4377).
                    if self.clicked.click(idx) {
                        return self.do_action(ids::ENTER);
                    }
                }
            }
        }
        vec![Action::Render]
    }

    fn selection(&self) -> Option<Selection> {
        Some(Selection {
            key: self.selected_key().cloned(),
            marked: self.marked_keys().into_iter().cloned().collect(),
            columns: self.selected_cells(),
            filter: self.filter_text.clone(),
        })
    }

    fn export_csv(&self) -> Option<String> {
        let mut out = String::new();
        csv_line(&mut out, self.columns.iter().map(|c| c.name.clone()));
        for row in self.index.rows() {
            csv_line(&mut out, row.cells.iter().map(|c| c.display(self.now)));
        }
        Some(out)
    }

    fn title(&self) -> String {
        let mut title = self.title.clone();
        if !self.filter_text.is_empty() {
            title = format!("{title} /{}", self.filter_text);
            if self.default_filter.as_deref() == Some(&self.filter_text) {
                title.push_str(" (default)");
            }
        }
        if self.hide_completed {
            title.push_str(" [completed hidden]");
        }
        if self.faults_only {
            title.push_str(" [faults only]");
        }
        title
    }

    /// `pods(ns)[12] /filter`, each part in the skin's title style for it.
    fn frame_title(&self, theme: &Theme) -> Option<Line<'static>> {
        // The parts keep the title's background.
        let part = |text: String, style| Span::styled(text, theme.title.patch(style));
        let base = theme.title;
        let mut spans = Vec::new();
        match self.title.split_once('(').and_then(|(name, rest)| {
            let (scope, after) = rest.split_once(')')?;
            Some((name, scope, after))
        }) {
            Some((name, scope, after)) => {
                spans.push(part(format!("{name}("), base));
                spans.push(part(scope.to_owned(), theme.title_highlight));
                spans.push(part(format!("){after}"), base));
            }
            None => spans.push(part(self.title.clone(), base)),
        }
        spans.push(part(format!("[{}]", self.index.len()), theme.title_counter));
        let title = self.title();
        let mut rest = &title[self.title.len()..];
        if !self.filter_text.is_empty() {
            let filter = format!(" /{}", self.filter_text);
            if let Some(after) = rest.strip_prefix(&filter) {
                spans.push(part(filter, theme.title_filter));
                rest = after;
            }
        }
        if !rest.is_empty() {
            spans.push(part(rest.to_owned(), base));
        }
        Some(Line::from(spans))
    }

    fn column_choices(&self) -> Option<Vec<(String, bool)>> {
        let shown = self.visible_columns();
        let hidden = (0..self.columns.len()).filter(|i| !shown.contains(i));
        let name = |i: usize, on| (self.columns[i].name.clone(), on);
        let choices: Vec<_> = shown
            .iter()
            .map(|&i| name(i, true))
            .chain(hidden.map(|i| name(i, false)))
            .collect();
        (!choices.is_empty()).then_some(choices)
    }

    fn resort(&mut self, view: &k9rs_core::Gvr, column: &str, descending: bool) {
        if *view != self.gvr {
            return;
        }
        let dir = if descending {
            SortDir::Desc
        } else {
            SortDir::Asc
        };
        // Also for columns still on their way.
        self.initial_sort = Some((column.to_owned(), dir));
        self.sort = None;
        if let Some(column) = self.columns.iter().position(|c| c.name == column) {
            self.sort = Some(SortIndicator { column, dir });
            self.publish_sort();
            self.rebuild(true);
        }
    }

    fn set_keymap(&mut self, table: &std::sync::Arc<crate::Keymap>) {
        self.keymap = Arc::clone(table);
    }

    fn set_mouse(&mut self, on: bool) {
        self.mouse_enabled = on;
    }

    fn set_column_layout(&mut self, layout: Option<ColumnLayout>) {
        self.layout = layout;
        self.apply_layout();
        self.fix_selected_column();
        self.relayout();
    }

    fn hints(&self) -> Vec<KeyHint> {
        let key = |id: &str| {
            self.keymap
                .keys_for(id)
                .first()
                .map_or_else(String::new, ToString::to_string)
        };
        vec![
            KeyHint::new(key(ids::ENTER), "view"),
            KeyHint::new(key(ids::MARK), "mark"),
            KeyHint::new(key(ids::TOGGLE_WIDE), "wide"),
            KeyHint::new(key(ids::SORT_NAME), "sort name"),
            KeyHint::new(key(ids::SORT_AGE), "sort age"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{Align, CellValue, ColumnKind, Delta, Health, Key, KeyCode};
    use k9rs_testkit::render_to_string;

    fn gvr() -> Gvr {
        Gvr::core("v1", "pods")
    }

    fn cols() -> Vec<ColumnSpec> {
        vec![
            ColumnSpec::text("NAMESPACE"),
            ColumnSpec::text("NAME"),
            ColumnSpec::text("STATUS"),
            ColumnSpec {
                name: "RESTARTS".into(),
                wide: false,
                align: Align::Right,
                kind: ColumnKind::Int,
            },
            ColumnSpec {
                name: "NODE".into(),
                wide: true,
                align: Align::Left,
                kind: ColumnKind::Text,
            },
        ]
    }

    fn row(name: &str, status: &str, restarts: i64, health: Health) -> Row {
        Row {
            key: ObjectKey::new(gvr(), Some("default".into()), name),
            cells: vec![
                CellValue::Text("default".into()),
                CellValue::Text(name.into()),
                CellValue::Text(status.into()),
                CellValue::Int(restarts),
                CellValue::Text("node-1".into()),
            ],
            health,
            labels: k9rs_core::Labels::default(),
        }
    }

    fn view() -> TableView {
        let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
            .with_now("2026-01-01T00:00:00Z".parse().unwrap())
            .with_mouse(true);
        v.handle_action(&Action::SetColumns(gvr(), cols()));
        v.handle_action(&Action::TableDelta(
            gvr(),
            Delta::reset(vec![
                row("web-2", "Running", 0, Health::Ok),
                row("api-1", "CrashLoopBackOff", 12, Health::Error),
                row("db-0", "Pending", 1, Health::Warn),
                row("job-x", "Completed", 0, Health::Completed),
            ]),
        ));
        v
    }

    fn press(v: &mut TableView, c: char) -> Vec<Action> {
        v.handle_action(&Action::Key(Key::new(KeyCode::Char(c))))
    }

    fn snapshot(v: &mut TableView, w: u16, h: u16) -> String {
        render_to_string(w, h, |f| v.draw(f, f.area()))
    }

    #[test]
    fn an_initial_sort_applies_when_the_columns_arrive() {
        let gvr = Gvr::pods();
        let mut v = TableView::new(gvr.clone(), Arc::new(Keymap::k9s())).with_sort("AGE", true);
        let cols = ["NAME", "AGE"].map(k9rs_core::ColumnSpec::text).to_vec();
        v.handle_action(&Action::SetColumns(gvr, cols));
        assert_eq!(v.sort(), Some((1, SortDir::Desc)));
    }

    #[test]
    fn default_sort_by_name_with_indicator() {
        let mut v = view();
        assert_eq!(v.visible_names(), ["api-1", "db-0", "job-x", "web-2"]);
        k9rs_testkit::insta::assert_snapshot!(snapshot(&mut v, 60, 6));
    }

    #[test]
    fn shift_keys_sort_and_toggle_direction() {
        let mut v = view();
        // Shift-S sorts by STATUS ascending (case-insensitive).
        press(&mut v, 'S');
        assert_eq!(v.visible_names(), ["job-x", "api-1", "db-0", "web-2"]);
        press(&mut v, 'S');
        assert_eq!(v.visible_names(), ["web-2", "db-0", "api-1", "job-x"]);
        press(&mut v, 'N');
        assert_eq!(v.sort(), Some((1, SortDir::Asc)));
        // No AGE column in this table.
        let out = press(&mut v, 'A');
        assert!(matches!(out.as_slice(), [Action::Status(_)]));
        k9rs_testkit::insta::assert_snapshot!(snapshot(&mut v, 60, 6));
    }

    #[test]
    fn typed_sort_is_numeric() {
        let mut v = view();
        v.handle_action(&Action::TableDelta(
            gvr(),
            Delta::upsert(vec![row("big", "Running", 100, Health::Ok)]),
        ));
        v.sort = Some(SortIndicator {
            column: 3,
            dir: SortDir::Desc,
        });
        v.rebuild(false);
        assert_eq!(v.visible_names()[0], "big");
    }

    #[test]
    fn wide_toggle() {
        let mut v = view();
        assert!(!snapshot(&mut v, 70, 6).contains("NODE"));
        press(&mut v, 'w');
        assert!(v.is_wide());
        let out = snapshot(&mut v, 70, 6);
        assert!(out.contains("NODE"));
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn filter_applies_and_highlights() {
        let mut v = view();
        v.handle_action(&Action::SetFilter("web".into()));
        assert_eq!(v.visible_names(), ["web-2"]);
        v.handle_action(&Action::SetFilter("crash".into()));
        assert_eq!(v.visible_names(), ["api-1"]);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 4)).unwrap();
        term.draw(|f| v.draw(f, f.area())).unwrap();
        // Highlighted cells use the theme's match style (black on yellow).
        let buf = term.backend().buffer();
        let hit = (0..60).any(|x| buf[(x, 1)].bg == ratatui::style::Color::Yellow);
        assert!(hit, "expected highlighted match");
        assert_eq!(v.title(), "pods /crash");
        v.handle_action(&Action::SetFilter("!crash".into()));
        assert_eq!(v.visible_len(), 3);
    }

    #[test]
    fn filter_highlight_snapshot() {
        let mut v = view();
        v.handle_action(&Action::SetFilter("run".into()));
        // Snapshot text only shows content; the highlight itself is asserted above.
        k9rs_testkit::insta::assert_snapshot!(snapshot(&mut v, 60, 5));
    }

    #[test]
    fn cursor_navigation_and_clamp() {
        let mut v = view();
        press(&mut v, 'j');
        press(&mut v, 'j');
        assert_eq!(v.cursor(), 2);
        press(&mut v, 'G');
        assert_eq!(v.cursor(), 3);
        press(&mut v, 'g');
        assert_eq!(v.cursor(), 0);
        press(&mut v, 'k');
        assert_eq!(v.cursor(), 0);
        v.handle_action(&Action::Key(Key::ctrl('d')));
        assert!(v.cursor() >= 1);
    }

    #[test]
    fn cursor_follows_object_and_clamps_when_rows_disappear() {
        let mut v = view();
        press(&mut v, 'G'); // web-2, index 3
        let first = v.index.rows().next().unwrap().key.clone();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(vec![first])));
        // removing some other row keeps the cursor on web-2 if it survived
        let sel = v.selected().map(|r| r.key.name.clone());
        assert!(sel.is_some());
        // Delete everything but one: cursor clamps.
        let keep = v.selected().unwrap().key.clone();
        let others: Vec<_> = v
            .index
            .rows()
            .map(|r| r.key.clone())
            .filter(|k| *k != keep)
            .collect();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(others)));
        assert_eq!(v.visible_len(), 1);
        assert_eq!(v.cursor(), 0);
        v.handle_action(&Action::TableDelta(gvr(), Delta::reset(vec![])));
        assert_eq!(v.cursor(), 0);
        assert!(v.selected().is_none());
        // Enter on empty table emits nothing
        assert!(
            v.handle_action(&Action::Key(Key::new(KeyCode::Enter)))
                .is_empty()
        );
    }

    #[test]
    fn deleted_selection_keeps_index() {
        let mut v = view();
        press(&mut v, 'j'); // db-0 at index 1
        let key = v.selected().unwrap().key.clone();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(vec![key])));
        assert_eq!(v.cursor(), 1);
        assert_eq!(v.selected().unwrap().key.name, "job-x");
    }

    #[test]
    fn marks_and_enter() {
        let mut v = view();
        press(&mut v, ' ');
        press(&mut v, 'j');
        press(&mut v, 'j');
        v.handle_action(&Action::Key(Key::ctrl(' ')));
        assert_eq!(v.marked().len(), 3);
        k9rs_testkit::insta::assert_snapshot!(snapshot(&mut v, 60, 6));
        v.handle_action(&Action::Key(Key {
            code: KeyCode::Char('\\'),
            ctrl: true,
            alt: false,
            shift: false,
        }));
        assert!(v.marked().is_empty());
        let out = v.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        let key = ObjectKey::new(gvr(), Some("default".into()), "job-x");
        assert_eq!(out, vec![Action::Select(key.clone())]);
        assert_eq!(v.selected_key(), Some(&key));
    }

    #[test]
    fn selection_exposes_cursor_marks_and_cells() {
        let mut v = view();
        press(&mut v, ' ');
        press(&mut v, 'j');
        press(&mut v, ' ');
        let sel = v.selection().unwrap();
        assert_eq!(sel.key.as_ref().map(|k| k.name.as_str()), Some("db-0"));
        let marked: Vec<_> = sel.marked.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(marked, ["api-1", "db-0"]);
        assert!(sel.columns.contains(&("STATUS".into(), "Pending".into())));
        assert!(sel.columns.contains(&("NODE".into(), "node-1".into())));
    }

    #[test]
    fn unbound_keys_pass_up_but_bound_ones_do_not() {
        let mut v = view();
        let k = Key::ctrl('d');
        // ctrl-d is half-page-down in this keymap: consumed.
        assert_eq!(v.handle_action(&Action::Key(k)), vec![Action::Render]);
        assert_eq!(
            press(&mut v, 'x'),
            vec![Action::Key(Key::new(KeyCode::Char('x')))]
        );
    }

    #[test]
    fn other_gvr_ignored_and_dim_on_reconnect() {
        let mut v = view();
        let other = Gvr::core("v1", "services");
        assert!(
            v.handle_action(&Action::TableDelta(other, Delta::reset(vec![])))
                .is_empty()
        );
        assert_eq!(v.visible_len(), 4);
        v.handle_action(&Action::ConnState(ConnState::Reconnecting { attempt: 1 }));
        assert!(v.dim);
    }

    #[test]
    fn mouse_click_and_wheel() {
        let mut v = view();
        snapshot(&mut v, 60, 6);
        v.handle_mouse(&MouseInput::Click { col: 3, row: 3 });
        assert_eq!(v.cursor(), 2);
        v.handle_mouse(&MouseInput::Click { col: 3, row: 0 }); // header: ignored
        assert_eq!(v.cursor(), 2);
        let mut off = TableView::new(gvr(), Arc::new(Keymap::k9s()));
        assert!(off.handle_mouse(&MouseInput::ScrollDown).is_empty());
    }

    // ---- filter integration, themes, background jobs ----

    use crate::jobs::Manual;
    use ratatui::style::{Color, Style};
    use std::fmt::Write as _;

    /// Render and dump runs of identical style as `{fg/bg|text}` (default styles bare).
    fn styled(v: &mut TableView, w: u16, h: u16) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| v.draw(f, f.area())).unwrap();
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..h {
            let mut run = String::new();
            let mut cur: Option<Style> = None;
            let flush = |out: &mut String, run: &mut String, st: Option<Style>| {
                if run.is_empty() {
                    return;
                }
                match st {
                    Some(s) if s.fg.is_some() || s.bg.is_some() || !s.add_modifier.is_empty() => {
                        let _ = write!(
                            out,
                            "{{{:?}/{:?}/{:?}|{}}}",
                            s.fg, s.bg, s.add_modifier, run
                        );
                    }
                    _ => out.push_str(run),
                }
                run.clear();
            };
            for x in 0..w {
                let c = &buf[(x, y)];
                let st = Style::new().fg(c.fg).bg(c.bg).add_modifier(c.modifier);
                let st = Style {
                    fg: (c.fg != Color::Reset).then_some(c.fg),
                    bg: (c.bg != Color::Reset).then_some(c.bg),
                    ..st
                };
                if cur != Some(st) {
                    flush(&mut out, &mut run, cur);
                    cur = Some(st);
                }
                run.push_str(c.symbol());
            }
            flush(&mut out, &mut run, cur);
            out.push('\n');
        }
        out
    }

    fn labelled_row(name: &str, app: &str) -> Row {
        let mut r = row(name, "Running", 0, Health::Ok);
        std::sync::Arc::make_mut(&mut r.labels).insert("app".into(), app.into());
        r
    }

    #[test]
    fn regex_filter_highlight_snapshot() {
        let mut v = view();
        v.handle_action(&Action::SetFilter("r(un|ash)".into()));
        assert_eq!(v.visible_len(), 2);
        k9rs_testkit::insta::assert_snapshot!(styled(&mut v, 60, 5));
    }

    #[test]
    fn fuzzy_filter_ranks_and_highlights() {
        let mut v = view();
        v.handle_action(&Action::SetFilter("~ap1".into()));
        assert_eq!(v.visible_names().first(), Some(&"api-1"));
        k9rs_testkit::insta::assert_snapshot!(styled(&mut v, 60, 5));
        // Ranking: a tighter match beats an earlier alphabetical one.
        let mut v = view();
        v.handle_action(&Action::TableDelta(
            gvr(),
            Delta::upsert(vec![
                row("xxwxxexxb", "Running", 0, Health::Ok),
                row("web", "Running", 0, Health::Ok),
            ]),
        ));
        v.handle_action(&Action::SetFilter("~web".into()));
        assert_eq!(v.visible_names()[0], "web");
    }

    #[test]
    fn selector_filter_uses_row_labels() {
        let mut v = view();
        v.handle_action(&Action::TableDelta(
            gvr(),
            Delta::reset(vec![
                labelled_row("a", "web"),
                labelled_row("b", "db"),
                labelled_row("c", "web"),
            ]),
        ));
        // Bare `app=web` and `-l app=web` both work (k9s parity).
        v.handle_action(&Action::SetFilter("app=web".into()));
        assert_eq!(v.visible_names(), ["a", "c"]);
        v.handle_action(&Action::SetFilter("-l app=db".into()));
        assert_eq!(v.visible_names(), ["b"]);
        v.handle_action(&Action::SetFilter("-l app=web c".into()));
        assert_eq!(v.visible_names(), ["c"]);
        k9rs_testkit::insta::assert_snapshot!(styled(&mut v, 60, 4));
    }

    #[test]
    fn invalid_selector_reports_error_and_keeps_previous_filter() {
        let mut v = view();
        v.handle_action(&Action::SetFilter("web".into()));
        assert_eq!(v.visible_names(), ["web-2"]);
        let out = v.handle_action(&Action::SetFilter("-l app in (".into()));
        assert!(matches!(out.first(), Some(Action::Error(m)) if m.starts_with("filter:")));
        assert!(v.filter_error().is_some());
        assert_eq!(v.visible_names(), ["web-2"]);
        v.handle_action(&Action::SetFilter(String::new()));
        assert!(v.filter_error().is_none());
        assert_eq!(v.visible_len(), 4);
    }

    #[test]
    fn highlights_split_across_cells() {
        let mut v = view();
        // Spans "default" and "web-2" through the joined text.
        v.handle_action(&Action::SetFilter("t web".into()));
        let hl = v.window_highlights_for_test();
        let cols: Vec<usize> = hl.values().flatten().map(|h| h.column).collect();
        assert_eq!(cols, [0, 1]);
    }

    #[test]
    fn skin_themed_table_snapshot() {
        let skin = k9rs_config::k9s::parse_skin(
            "t",
            "k9s:\n  body:\n    bgColor: '#282a36'\n  views:\n    table:\n      fgColor: '#f8f8f2'\n      bgColor: '#282a36'\n      cursorFgColor: black\n      cursorBgColor: aqua\n      header:\n        fgColor: '#ff79c6'\n  frame:\n    status:\n      errorColor: '#ff5555'\n      pendingColor: orange\n      completedColor: gray\n",
        )
        .unwrap()
        .value
        .k9s;
        let mut v = view().with_theme(Theme::from_skin(&skin));
        v.handle_action(&Action::SetFilter("o".into()));
        k9rs_testkit::insta::assert_snapshot!(styled(&mut v, 60, 5));
    }

    #[test]
    fn downsampled_theme_renders_256_colours() {
        let skin = k9rs_config::k9s::parse_skin(
            "t",
            "k9s:\n  views:\n    table:\n      fgColor: '#1e90ff'\n",
        )
        .unwrap()
        .value
        .k9s;
        let theme = Theme::from_skin(&skin).downsampled(crate::ColorMode::Ansi256);
        let mut v = view().with_theme(theme);
        let out = styled(&mut v, 60, 5);
        assert!(out.contains("Indexed(33)"), "{out}");
        assert!(!out.contains("Rgb"));
    }

    fn big_view(exec: Arc<Manual>) -> TableView {
        let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
            .with_now("2026-01-01T00:00:00Z".parse().unwrap())
            .with_executor(exec)
            .with_async_threshold(3);
        v.handle_action(&Action::SetColumns(gvr(), cols()));
        v.handle_action(&Action::TableDelta(
            gvr(),
            Delta::reset(
                ["d", "b", "a", "c", "e"]
                    .iter()
                    .map(|n| row(n, "Running", 0, Health::Ok))
                    .collect::<Vec<_>>(),
            ),
        ));
        v
    }

    #[test]
    fn large_tables_filter_in_the_background_latest_wins() {
        let exec = Arc::new(Manual::new());
        let mut v = big_view(exec.clone());
        // Nothing shown until the job runs.
        assert!(v.is_busy());
        assert_eq!(v.visible_len(), 0);
        exec.run_all();
        v.handle_action(&Action::Tick);
        assert_eq!(v.visible_names(), ["a", "b", "c", "d", "e"]);
        assert!(!v.is_busy());

        // Two filters typed quickly: only the newest result is applied, even if
        // the older job finishes last.
        v.handle_action(&Action::SetFilter("default a ".into()));
        v.handle_action(&Action::SetFilter("default e ".into()));
        assert_eq!(exec.pending(), 2);
        assert_eq!(v.visible_len(), 5, "old order stays while computing");
        exec.run_newest_first();
        v.handle_action(&Action::Tick);
        assert_eq!(v.visible_names(), ["e"]);
    }

    #[test]
    fn shrinking_below_threshold_goes_synchronous_and_cancels_jobs() {
        let exec = Arc::new(Manual::new());
        let mut v = big_view(exec.clone());
        exec.run_all();
        v.handle_action(&Action::Tick);
        v.handle_action(&Action::SetFilter("default a ".into())); // job queued
        let keys: Vec<_> = v.index.rows().map(|r| r.key.clone()).take(3).collect();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(keys)));
        assert_eq!(v.index.total(), 2);
        exec.run_all();
        v.handle_action(&Action::Tick);
        // The stale "a" job did not clobber the synchronous result.
        assert!(!v.is_busy());
        assert!(v.visible_len() <= 2);
    }

    #[test]
    fn age_column_widens_on_tick() {
        let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
            .with_now("2000-01-01T00:00:01Z".parse().unwrap())
            .with_clock(|| "2000-01-01T00:05:30Z".parse().unwrap());
        v.handle_action(&Action::SetColumns(
            gvr(),
            vec![
                ColumnSpec::text("NAME"),
                ColumnSpec {
                    name: "A".into(),
                    wide: false,
                    align: Align::Right,
                    kind: ColumnKind::Timestamp,
                },
            ],
        ));
        let ts: Timestamp = "2000-01-01T00:00:00Z".parse().unwrap();
        let mut r = row("x", "", 0, Health::Ok);
        r.cells = vec![CellValue::Text("x".into()), CellValue::Timestamp(ts)];
        v.handle_action(&Action::TableDelta(gvr(), Delta::reset(vec![r])));
        snapshot(&mut v, 40, 4); // sets the page size
        let before = v.state.natural_width(1).unwrap();
        // Tick moves the clock on a day: "1s" becomes "5m30s".
        v.handle_action(&Action::Tick);
        let after = v.state.natural_width(1).unwrap();
        assert!(after > before, "{before} -> {after}");
        assert!(snapshot(&mut v, 40, 4).contains("5m30s"));
    }

    /// Ascending and descending order of rows `r1..r3` for one column kind.
    fn typed_case(kind: ColumnKind, values: [CellValue; 3], asc: [&str; 3], desc: [&str; 3]) {
        let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
            .with_now("2026-01-01T00:00:00Z".parse().unwrap());
        v.handle_action(&Action::SetColumns(
            gvr(),
            vec![
                ColumnSpec::text("NAME"),
                ColumnSpec {
                    name: "V".into(),
                    wide: false,
                    align: Align::Right,
                    kind,
                },
            ],
        ));
        let rows = ["r1", "r2", "r3"]
            .into_iter()
            .zip(values)
            .map(|(n, val)| {
                let mut r = row(n, "", 0, Health::Ok);
                r.cells = vec![CellValue::Text(n.into()), val];
                r
            })
            .collect::<Vec<_>>();
        v.handle_action(&Action::TableDelta(gvr(), Delta::reset(rows)));
        // Column 1 is the typed one: move the cursor there and sort by it.
        v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
        press(&mut v, 'O');
        assert_eq!(v.visible_names(), asc, "{kind:?} ascending");
        press(&mut v, 'O');
        assert_eq!(v.visible_names(), desc, "{kind:?} descending");
    }

    fn shift_key(code: KeyCode) -> Key {
        Key {
            code,
            ctrl: false,
            alt: false,
            shift: true,
        }
    }

    #[test]
    fn shift_o_sorts_by_every_column_kind() {
        use k9rs_core::{Quantity, SignedDuration};
        let ts = |s: &str| CellValue::Timestamp(s.parse().unwrap());
        typed_case(
            ColumnKind::Text,
            [
                CellValue::Text("b".into()),
                CellValue::Text("A".into()),
                CellValue::Text("c".into()),
            ],
            ["r2", "r1", "r3"],
            ["r3", "r1", "r2"],
        );
        typed_case(
            ColumnKind::Int,
            [CellValue::Int(10), CellValue::Int(-2), CellValue::Int(3)],
            ["r2", "r3", "r1"],
            ["r1", "r3", "r2"],
        );
        typed_case(
            ColumnKind::Quantity,
            [
                CellValue::Quantity(Quantity::from_units(1024)),
                CellValue::Quantity(Quantity::from_units(1)),
                CellValue::Quantity(Quantity::from_units(1_000_000)),
            ],
            ["r2", "r1", "r3"],
            ["r3", "r1", "r2"],
        );
        typed_case(
            ColumnKind::Cpu,
            [
                CellValue::Cpu(Quantity::from_milli(500)),
                CellValue::Cpu(Quantity::from_milli(2000)),
                CellValue::Cpu(Quantity::from_milli(100)),
            ],
            ["r3", "r1", "r2"],
            ["r2", "r1", "r3"],
        );
        typed_case(
            ColumnKind::Memory,
            [
                CellValue::Memory(Quantity::from_units(512 << 20)),
                CellValue::Memory(Quantity::from_units(4 << 30)),
                CellValue::Memory(Quantity::from_units(64 << 20)),
            ],
            ["r3", "r1", "r2"],
            ["r2", "r1", "r3"],
        );
        typed_case(
            ColumnKind::Timestamp,
            [
                ts("2026-03-01T00:00:00Z"),
                ts("2025-12-31T00:00:00Z"),
                ts("2026-01-15T00:00:00Z"),
            ],
            ["r2", "r3", "r1"],
            ["r1", "r3", "r2"],
        );
        typed_case(
            ColumnKind::Duration,
            [
                CellValue::Duration(SignedDuration::from_secs(3600)),
                CellValue::Duration(SignedDuration::from_secs(60)),
                CellValue::Duration(SignedDuration::from_secs(86400)),
            ],
            ["r2", "r1", "r3"],
            ["r3", "r1", "r2"],
        );
        typed_case(
            ColumnKind::Percent,
            [
                CellValue::Percent(50.0),
                CellValue::Percent(7.5),
                CellValue::Percent(99.9),
            ],
            ["r2", "r1", "r3"],
            ["r3", "r1", "r2"],
        );
        // Bool has two values: ties fall back to (namespace, name) order.
        typed_case(
            ColumnKind::Bool,
            [
                CellValue::Bool(true),
                CellValue::Bool(false),
                CellValue::Bool(false),
            ],
            ["r2", "r3", "r1"],
            ["r1", "r2", "r3"],
        );
    }

    #[test]
    fn missing_values_sort_last_in_both_directions() {
        let mut v = view();
        v.handle_action(&Action::TableDelta(
            gvr(),
            Delta::upsert([{
                let mut r = row("gap", "", 0, Health::Ok);
                r.cells[3] = CellValue::Missing;
                r
            }]),
        ));
        // RESTARTS is column 3.
        v.sort = Some(SortIndicator {
            column: 3,
            dir: SortDir::Asc,
        });
        v.rebuild(false);
        assert_eq!(v.visible_names().last(), Some(&"gap"));
        v.sort = Some(SortIndicator {
            column: 3,
            dir: SortDir::Desc,
        });
        v.rebuild(false);
        assert_eq!(v.visible_names().last(), Some(&"gap"));
    }

    #[test]
    fn column_keys_move_the_cursor_and_wrap() {
        let mut v = view();
        // Sorted by NAME, so the cursor starts on NAME (1).
        assert_eq!(v.selected_column, 1);
        let out = v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
        assert_eq!(v.selected_column, 2);
        assert!(matches!(out.as_slice(), [Action::Status(s)] if s == "column STATUS"));
        // NODE (4) is wide and hidden: RESTARTS (3) wraps to NAMESPACE (0).
        v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
        v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
        assert_eq!(v.selected_column, 0, "wraps past RESTARTS to NAMESPACE");
        v.handle_action(&Action::Key(shift_key(KeyCode::Left)));
        assert_eq!(v.selected_column, 3, "wraps before NAMESPACE to RESTARTS");
        // Wide mode makes NODE reachable.
        press(&mut v, 'w');
        v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
        assert_eq!(v.selected_column, 4);
    }

    #[test]
    fn selection_follows_the_sort_and_leaves_hidden_columns() {
        let mut v = view();
        v.handle_action(&Action::Key(shift_key(KeyCode::Right)));
        press(&mut v, 'O');
        assert_eq!(v.sort(), Some((2, SortDir::Asc)));
        // Shift-S moves the cursor onto the column it sorted by.
        press(&mut v, 'N');
        assert_eq!(v.selected_column, 1);
        // Select the wide NODE column, then hide wide columns again: the cursor
        // must land on a visible column (the sort column, here NAME).
        press(&mut v, 'w');
        v.selected_column = 4;
        press(&mut v, 'w');
        assert!(v.visible_columns().contains(&v.selected_column));
        assert_eq!(v.selected_column, 1);
    }

    #[test]
    fn shift_o_on_a_missing_column_is_a_no_op() {
        let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()));
        press(&mut v, 'O');
        assert_eq!(v.sort(), None);
    }
}
