//! [`TableView`]: a resource list with sorting, filtering, marks and a cursor.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use k9rs_core::{Action, ColumnSpec, ConnState, Gvr, Key, ObjectKey, Row, RowStore, Timestamp};
use k9rs_filter::{FilterError, FilterSpec};
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::component::{Component, KeyHint, Selection};
use crate::input::MouseInput;
use crate::jobs::{Blocking, Executor, LatestWins};
use crate::keymap::{KeyMatcher, Keymap, Lookup, ids};
use crate::theme::Theme;
use crate::widgets::{
    CellHighlight, ResourceTable, RowRef, RowSource, SortDir, SortIndicator, TableState,
};

/// Above this many rows, filtering and sorting run on a background job
/// ([`LatestWins`]) instead of the render path.
pub const ASYNC_THRESHOLD: usize = 5_000;

/// Rows per wheel notch.
const WHEEL_STEP: isize = 3;

/// The displayed text of a row: its cells joined with single spaces. Filters
/// match against this text.
fn row_text(row: &Row, now: Timestamp) -> String {
    let mut out = String::new();
    for c in &row.cells {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&c.display(now));
    }
    out
}

/// Filter then sort: the display order for `store`. Pure, so it can run on any thread.
///
/// Rows are sorted by `(column, desc)` first. A plain filter keeps matching rows
/// in that order. A fuzzy filter (`~x`, `-f x`) then re-orders the survivors by
/// match score, best first; the sort order breaks ties (the sort is stable).
fn compute_order(
    store: &RowStore,
    sort: (usize, bool),
    filter: &FilterSpec,
    hidden_status: Option<usize>,
    now: Timestamp,
) -> Vec<ObjectKey> {
    let mut rows = store.sorted(sort.0, sort.1);
    if let Some(col) = hidden_status {
        rows.retain(|r| !is_completed(r, col, now));
    }
    if filter.is_empty() {
        return rows.into_iter().map(|r| r.key.clone()).collect();
    }
    let mut hits: Vec<(u32, &Row)> = rows
        .into_iter()
        .filter_map(|r| {
            filter
                .matches_row(&row_text(r, now), &r.labels)
                .map(|m| (m.score, r))
        })
        .collect();
    if filter.ranks_by_score() {
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
    }
    hits.into_iter().map(|(_, r)| r.key.clone()).collect()
}

/// Did the pod of this row finish successfully? `status` is the STATUS column.
fn is_completed(row: &Row, status: usize, now: Timestamp) -> bool {
    row.cells
        .get(status)
        .is_some_and(|c| matches!(c.display(now).as_str(), "Completed" | "Succeeded"))
}

struct View<'a> {
    store: &'a RowStore,
    order: &'a [ObjectKey],
    marks: &'a HashSet<ObjectKey>,
    highlights: &'a HashMap<usize, Vec<CellHighlight>>,
}

impl RowSource for View<'_> {
    fn len(&self) -> usize {
        self.order.len()
    }
    fn get(&self, i: usize) -> Option<RowRef<'_>> {
        let key = self.order.get(i)?;
        Some(RowRef {
            row: self.store.get(key)?,
            marked: self.marks.contains(key),
            highlights: self.highlights.get(&i).map_or(&[], Vec::as_slice),
        })
    }
}

/// A table of one resource type. Feed it [`Action::SetColumns`] and
/// [`Action::TableDelta`] for its [`Gvr`].
#[allow(clippy::struct_excessive_bools)]
pub struct TableView {
    gvr: Gvr,
    title: String,
    columns: Vec<ColumnSpec>,
    /// Shared so a background job can read it without copying; deltas copy on
    /// write only while a job holds a reference.
    store: Arc<RowStore>,
    /// Display order: filtered and sorted.
    order: Vec<ObjectKey>,
    filter_text: String,
    filter: FilterSpec,
    filter_error: Option<FilterError>,
    jobs: LatestWins<Vec<ObjectKey>>,
    executor: Arc<dyn Executor>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    async_threshold: usize,
    pending_relayout: bool,
    sort: Option<SortIndicator>,
    wide: bool,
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
            store: Arc::new(RowStore::new()),
            order: Vec::new(),
            filter_text: String::new(),
            filter: FilterSpec::compile(""),
            filter_error: None,
            jobs: LatestWins::new(Arc::new(Blocking)),
            executor: Arc::new(Blocking),
            wake: None,
            async_threshold: ASYNC_THRESHOLD,
            pending_relayout: false,
            sort: None,
            wide: false,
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

    /// Change the title after construction.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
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

    /// Row count above which filtering and sorting leave the render path
    /// (default [`ASYNC_THRESHOLD`]).
    pub fn with_async_threshold(mut self, rows: usize) -> Self {
        self.async_threshold = rows;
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
        self.order.len()
    }

    /// Index of the cursor in the visible rows.
    pub fn cursor(&self) -> usize {
        self.state.selected()
    }

    /// The row under the cursor.
    pub fn selected(&self) -> Option<&Row> {
        self.order
            .get(self.state.selected())
            .and_then(|k| self.store.get(k))
    }

    /// Key of the row under the cursor.
    pub fn selected_key(&self) -> Option<&ObjectKey> {
        self.order.get(self.state.selected())
    }

    /// Marked rows that are currently visible, in display order.
    pub fn marked_keys(&self) -> Vec<&ObjectKey> {
        self.order
            .iter()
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
        self.order.iter().map(|k| k.name.as_str()).collect()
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

    /// Recompute filtered+sorted order. Small tables do it inline; large ones
    /// submit a latest-wins job and keep showing the old order until it lands
    /// (see [`Self::poll_jobs`]).
    fn rebuild(&mut self, relayout: bool) {
        if self.store.len() > self.async_threshold {
            self.pending_relayout |= relayout;
            let (store, sort, filter, hidden, now) = (
                Arc::clone(&self.store),
                self.sort_key(),
                self.filter.clone(),
                self.hidden_status(),
                self.now,
            );
            self.jobs
                .submit(move || compute_order(&store, sort, &filter, hidden, now));
        } else {
            self.jobs.cancel();
            let order = compute_order(
                &self.store,
                self.sort_key(),
                &self.filter,
                self.hidden_status(),
                self.now,
            );
            self.apply_order(order, relayout);
        }
    }

    /// Take a finished background result, if any. Returns whether the view changed.
    fn poll_jobs(&mut self) -> bool {
        let Some(order) = self.jobs.poll() else {
            return false;
        };
        let relayout = std::mem::take(&mut self.pending_relayout);
        self.apply_order(order, relayout);
        true
    }

    /// Install a new display order, keeping the cursor on the same object if it
    /// survived, else at the same index clamped into range.
    fn apply_order(&mut self, order: Vec<ObjectKey>, relayout: bool) {
        let prev_key = self.order.get(self.state.selected()).cloned();
        let prev_idx = self.state.selected();
        self.order = order;
        self.marks.retain(|k| self.store.get(k).is_some());
        let pos = prev_key.and_then(|k| self.order.iter().position(|o| *o == k));
        self.state.select(pos.unwrap_or(prev_idx), self.order.len());
        let wanted = self.pending_selection.as_ref().and_then(|(ns, name)| {
            self.order
                .iter()
                .position(|k| k.namespace == *ns && k.name == *name)
        });
        if let Some(i) = wanted {
            self.state.select(i, self.order.len());
            self.pending_selection = None;
        }
        self.mark_anchor = None;
        if relayout {
            self.relayout();
        }
    }

    fn relayout(&mut self) {
        let empty = HashMap::new();
        let view = View {
            store: &self.store,
            order: &self.order,
            marks: &self.marks,
            highlights: &empty,
        };
        self.state.relayout(&self.columns, &view, self.now);
    }

    fn set_sort_column(&mut self, name: &str) -> Vec<Action> {
        let Some(col) = self.column_named(name) else {
            return vec![Action::Status(format!("no {name} column"))];
        };
        let dir = match self.sort {
            Some(s) if s.column == col => s.dir.flip(),
            _ => SortDir::Asc,
        };
        self.sort = Some(SortIndicator { column: col, dir });
        self.rebuild(false);
        Vec::new()
    }

    fn toggle_mark(&mut self) {
        let idx = self.state.selected();
        if let Some(k) = self.order.get(idx).cloned() {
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
        for k in self.order.iter().skip(a).take(b + 1 - a) {
            self.marks.insert(k.clone());
        }
        self.mark_anchor = Some(cur);
    }

    fn do_action(&mut self, id: &str) -> Vec<Action> {
        let len = self.order.len();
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
            ids::TOGGLE_WIDE => self.wide = !self.wide,
            ids::HIDE_COMPLETED if self.gvr.resource == "pods" => {
                self.hide_completed = !self.hide_completed;
                self.rebuild(false);
            }
            ids::SORT_NAME => return self.set_sort_column("NAME"),
            ids::SORT_AGE => return self.set_sort_column("AGE"),
            ids::SORT_STATUS => return self.set_sort_column("STATUS"),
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
        let end = (self.state.offset() + self.state.page_size()).min(self.order.len());
        for i in self.state.offset()..end {
            let Some(row) = self.order.get(i).and_then(|k| self.store.get(k)) else {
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

impl Component for TableView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::SetColumns(gvr, cols) if *gvr == self.gvr => {
                self.columns.clone_from(cols);
                if self.sort.is_some_and(|s| s.column >= cols.len()) {
                    self.sort = None;
                }
                if self.sort.is_none() {
                    self.sort = Some(SortIndicator {
                        column: self.name_column(),
                        dir: SortDir::Asc,
                    });
                }
                self.rebuild(true);
                vec![Action::Render]
            }
            Action::TableDelta(gvr, delta) if *gvr == self.gvr => {
                Arc::make_mut(&mut self.store).apply(delta.clone());
                self.rebuild(true);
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
                    store: &self.store,
                    order: &self.order,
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
            .fit_viewport(usize::from(area.height.saturating_sub(1)), self.order.len());
        let highlights = self.window_highlights();
        let view = View {
            store: &self.store,
            order: &self.order,
            marks: &self.marks,
            highlights: &highlights,
        };
        let widget = ResourceTable::new(&self.columns, &view, &self.theme, self.now)
            .wide(self.wide)
            .sorted_by(self.sort)
            .dim(self.dim);
        frame.render_stateful_widget(widget, area, &mut self.state);
        if !self.drawn && !self.order.is_empty() {
            self.drawn = true;
            tracing::debug!(
                target: "profile",
                gvr = %self.gvr,
                rows = self.order.len(),
                at_us = Timestamp::now().as_microsecond(),
                "first rows drawn"
            );
        }
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        if !self.mouse_enabled {
            return Vec::new();
        }
        let len = self.order.len();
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
        title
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
            labels: std::collections::BTreeMap::default(),
        }
    }

    fn view() -> TableView {
        let mut v = TableView::new(gvr(), Arc::new(Keymap::k9s()))
            .with_now("2026-01-01T00:00:00Z".parse().unwrap())
            .with_mouse(true);
        v.handle_action(&Action::SetColumns(gvr(), cols()));
        v.handle_action(&Action::TableDelta(
            gvr(),
            Delta::Reset(vec![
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
            Delta::Upsert(vec![row("big", "Running", 100, Health::Ok)]),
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
        let first = v.store.iter().next().unwrap().key.clone();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(vec![first])));
        // removing some other row keeps the cursor on web-2 if it survived
        let sel = v.selected().map(|r| r.key.name.clone());
        assert!(sel.is_some());
        // Delete everything but one: cursor clamps.
        let keep = v.selected().unwrap().key.clone();
        let others: Vec<_> = v
            .store
            .iter()
            .map(|r| r.key.clone())
            .filter(|k| *k != keep)
            .collect();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(others)));
        assert_eq!(v.visible_len(), 1);
        assert_eq!(v.cursor(), 0);
        v.handle_action(&Action::TableDelta(gvr(), Delta::Reset(vec![])));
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
            v.handle_action(&Action::TableDelta(other, Delta::Reset(vec![])))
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
        r.labels.insert("app".into(), app.into());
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
            Delta::Upsert(vec![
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
            Delta::Reset(vec![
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
            Delta::Reset(
                ["d", "b", "a", "c", "e"]
                    .iter()
                    .map(|n| row(n, "Running", 0, Health::Ok))
                    .collect(),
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
        let keys: Vec<_> = v.store.iter().map(|r| r.key.clone()).take(3).collect();
        v.handle_action(&Action::TableDelta(gvr(), Delta::Delete(keys)));
        assert_eq!(v.store.len(), 2);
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
        v.handle_action(&Action::TableDelta(gvr(), Delta::Reset(vec![r])));
        snapshot(&mut v, 40, 4); // sets the page size
        let before = v.state.natural_width(1).unwrap();
        // Tick moves the clock on a day: "1s" becomes "5m30s".
        v.handle_action(&Action::Tick);
        let after = v.state.natural_width(1).unwrap();
        assert!(after > before, "{before} -> {after}");
        assert!(snapshot(&mut v, 40, 4).contains("5m30s"));
    }
}
