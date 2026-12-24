//! The virtualised resource table.
//!
//! [`ResourceTable`] is a `StatefulWidget` that formats cells **only for the rows
//! inside the viewport**. Column widths live in [`TableState`] and are recomputed
//! by [`TableState::relayout`] when the data changes, never per frame.

use std::ops::Range;

use k9rs_core::{Align, CellValue, ColumnKind, ColumnSpec, Row, Timestamp};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::StatefulWidget;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::Theme;

/// Gap between columns.
const GAP: u16 = 2;
/// Widest a non-flex column gets from content.
const MAX_COL: u16 = 48;
/// Narrowest the flex (NAME) column is squeezed to before columns are cut off.
const MIN_FLEX: u16 = 12;
/// Rows sampled when measuring column widths (keeps `relayout` O(1) in table size).
const SAMPLE_ROWS: usize = 2000;

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDir {
    /// Smallest first.
    #[default]
    Asc,
    /// Largest first.
    Desc,
}

impl SortDir {
    /// The other direction.
    pub fn flip(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }

    fn glyph(self) -> char {
        match self {
            Self::Asc => '↑',
            Self::Desc => '↓',
        }
    }
}

/// Which column the header marks as sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortIndicator {
    /// Index into the full column list.
    pub column: usize,
    /// Direction arrow.
    pub dir: SortDir,
}

/// A byte range within the *displayed* text of one cell, drawn with the match style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellHighlight {
    /// Column index into the full column list.
    pub column: usize,
    /// Byte range in the displayed text.
    pub range: Range<usize>,
}

/// One row as seen by the widget.
#[derive(Debug, Clone, Copy)]
pub struct RowRef<'a> {
    /// The row data.
    pub row: &'a Row,
    /// Whether the row is marked.
    pub marked: bool,
    /// Optional match highlights.
    pub highlights: &'a [CellHighlight],
}

/// Where the widget gets rows. `get` is only called for visible rows (and for the
/// width sample in [`TableState::relayout`]).
pub trait RowSource {
    /// Number of rows.
    fn len(&self) -> usize;
    /// True when there are no rows.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The row at display position `index`.
    fn get(&self, index: usize) -> Option<RowRef<'_>>;
}

/// Scroll/selection state plus the cached column layout.
#[derive(Debug, Clone, Default)]
pub struct TableState {
    offset: usize,
    selected: usize,
    /// Natural (content-based) width per column, indexed by full column index.
    natural: Vec<u16>,
    flex: usize,
    /// Rows visible in the last frame.
    page: usize,
}

impl TableState {
    /// Index of the first visible row.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Index of the selected row (display position).
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Body rows that fit in the last drawn frame (at least 1).
    pub fn page_size(&self) -> usize {
        self.page.max(1)
    }

    /// Select `index`, clamped to `len`.
    pub fn select(&mut self, index: usize, len: usize) {
        self.selected = index.min(len.saturating_sub(1));
    }

    /// Move the selection by `delta`, clamped to `[0, len)`.
    pub fn move_by(&mut self, delta: isize, len: usize) {
        let target = self.selected.saturating_add_signed(delta);
        self.select(target, len);
    }

    /// Clamp selection and offset after the row count changed.
    pub fn clamp(&mut self, len: usize) {
        self.selected = self.selected.min(len.saturating_sub(1));
        self.offset = self.offset.min(len.saturating_sub(1));
    }

    /// Scroll the viewport by `delta` rows without moving the selection past it.
    pub fn scroll_by(&mut self, delta: isize, len: usize) {
        let max = len.saturating_sub(self.page_size());
        self.offset = self.offset.saturating_add_signed(delta).min(max);
        self.selected = self.selected.clamp(
            self.offset,
            (self.offset + self.page_size() - 1).min(len.saturating_sub(1)),
        );
    }

    /// Record the viewport height and keep the selection inside it.
    pub fn fit_viewport(&mut self, body_h: usize, len: usize) {
        self.page = body_h;
        self.clamp(len);
        if body_h > 0 {
            if self.selected < self.offset {
                self.offset = self.selected;
            } else if self.selected >= self.offset + body_h {
                self.offset = self.selected + 1 - body_h;
            }
        }
    }

    /// Recompute natural column widths from the header and a sample of rows.
    /// Call when columns or data change, **not** every frame.
    pub fn relayout(&mut self, columns: &[ColumnSpec], source: &dyn RowSource, now: Timestamp) {
        self.flex = flex_column(columns);
        self.natural = columns
            .iter()
            .map(|c| u16::try_from(c.name.width() + 2).unwrap_or(u16::MAX))
            .collect();
        for i in 0..source.len().min(SAMPLE_ROWS) {
            let Some(r) = source.get(i) else { continue };
            for (c, cell) in r.row.cells.iter().enumerate().take(columns.len()) {
                let w = display_width(cell, now);
                if w > self.natural[c] {
                    self.natural[c] = w;
                }
            }
        }
        for (c, w) in self.natural.iter_mut().enumerate() {
            if c != self.flex {
                *w = (*w).min(MAX_COL);
            }
        }
    }

    /// Widen the natural width of time columns (`Timestamp`/`Duration`: AGE and
    /// friends) when the visible rows now render wider than before, for example
    /// `59s` becoming `1m10s`. Cheap: it measures only the visible window, and
    /// never shrinks (shrinking would make columns jitter). Returns whether
    /// anything changed. Call it on `Tick`.
    pub fn grow_time_columns(
        &mut self,
        columns: &[ColumnSpec],
        source: &dyn RowSource,
        now: Timestamp,
    ) -> bool {
        let time_cols: Vec<usize> = columns
            .iter()
            .enumerate()
            .filter(|(_, c)| matches!(c.kind, ColumnKind::Timestamp | ColumnKind::Duration))
            .map(|(i, _)| i)
            .collect();
        if time_cols.is_empty() {
            return false;
        }
        let end = (self.offset + self.page.max(1)).min(source.len());
        let mut changed = false;
        for i in self.offset..end {
            let Some(r) = source.get(i) else { continue };
            for &c in &time_cols {
                let (Some(cell), Some(nat)) = (r.row.cells.get(c), self.natural.get_mut(c)) else {
                    continue;
                };
                let w = display_width(cell, now).min(MAX_COL);
                if w > *nat {
                    *nat = w;
                    changed = true;
                }
            }
        }
        changed
    }

    /// The natural width computed for column `col` (tests).
    pub fn natural_width(&self, col: usize) -> Option<u16> {
        self.natural.get(col).copied()
    }

    /// Final widths for the visible columns given the available width. Pure and
    /// cheap (a handful of integer ops per column).
    pub fn column_widths(
        &self,
        columns: &[ColumnSpec],
        wide: bool,
        avail: u16,
    ) -> Vec<(usize, u16)> {
        let shown: Vec<usize> = (0..columns.len())
            .filter(|&i| wide || !columns[i].wide)
            .collect();
        self.widths_of(&shown, avail)
    }

    /// [`column_widths`](Self::column_widths) of the columns `shown`, in that
    /// order.
    pub fn widths_of(&self, shown: &[usize], avail: u16) -> Vec<(usize, u16)> {
        let mut cols: Vec<(usize, u16)> = shown
            .iter()
            .map(|&i| (i, self.natural.get(i).copied().unwrap_or(8)))
            .collect();
        let total = |cols: &[(usize, u16)]| -> u32 {
            cols.iter().map(|(_, w)| u32::from(*w)).sum::<u32>()
                + u32::from(GAP) * u32::try_from(cols.len().saturating_sub(1)).unwrap_or(u32::MAX)
        };
        let mut over = total(&cols).saturating_sub(u32::from(avail));
        if over > 0
            && let Some((_, w)) = cols.iter_mut().find(|(i, _)| *i == self.flex)
        {
            let shrink = over.min(u32::from(w.saturating_sub(MIN_FLEX)));
            *w -= u16::try_from(shrink).unwrap_or(0);
            over -= shrink;
        }
        if over > 0 {
            // Drop trailing columns that do not fit; the last kept one is clipped at render.
            while cols.len() > 1 && total(&cols) > u32::from(avail) {
                cols.pop();
            }
        }
        cols
    }
}

fn flex_column(columns: &[ColumnSpec]) -> usize {
    columns
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case("NAME"))
        .unwrap_or(0)
}

fn display_width(cell: &CellValue, now: Timestamp) -> u16 {
    let w = match cell {
        // Avoid allocating for the common case.
        CellValue::Text(s) => s.width(),
        other => other.display(now).width(),
    };
    u16::try_from(w).unwrap_or(u16::MAX)
}

/// The table widget. Build one per frame; it borrows everything.
pub struct ResourceTable<'a> {
    columns: &'a [ColumnSpec],
    source: &'a dyn RowSource,
    theme: &'a Theme,
    now: Timestamp,
    wide: bool,
    order: Option<&'a [usize]>,
    sort: Option<SortIndicator>,
    dim: bool,
    levels: UsageLevels,
}

impl<'a> ResourceTable<'a> {
    /// A table over `columns` and `source`.
    pub fn new(
        columns: &'a [ColumnSpec],
        source: &'a dyn RowSource,
        theme: &'a Theme,
        now: Timestamp,
    ) -> Self {
        Self {
            columns,
            source,
            theme,
            now,
            wide: false,
            order: None,
            sort: None,
            dim: false,
            levels: UsageLevels::default(),
        }
    }

    /// Show `wide` columns too.
    pub fn wide(mut self, wide: bool) -> Self {
        self.wide = wide;
        self
    }

    /// Show exactly these columns, in this order, whatever
    /// [`wide`](Self::wide) says.
    pub fn order(mut self, order: Option<&'a [usize]>) -> Self {
        self.order = order;
        self
    }

    /// Mark a column as sorted in the header.
    pub fn sorted_by(mut self, sort: Option<SortIndicator>) -> Self {
        self.sort = sort;
        self
    }

    /// Colour usage percentages at these levels.
    pub fn levels(mut self, levels: UsageLevels) -> Self {
        self.levels = levels;
        self
    }

    /// Dim all rows (used while reconnecting / stale).
    pub fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }
}

/// Usage percentages at which a `%CPU…` or `%MEM…` cell is coloured
/// (`k9s.thresholds`): `(warn, critical)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageLevels {
    /// For CPU columns.
    pub cpu: (i32, i32),
    /// For memory columns.
    pub memory: (i32, i32),
}

impl Default for UsageLevels {
    fn default() -> Self {
        Self {
            cpu: (70, 90),
            memory: (70, 90),
        }
    }
}

impl UsageLevels {
    /// The style a cell of `column` adds to its row, if it is over a level.
    pub(crate) fn style(&self, column: &str, cell: &CellValue, theme: &Theme) -> Option<Style> {
        let CellValue::Percent(p) = cell else {
            return None;
        };
        // Table columns are `%CPU…`; `:capacity` ones are `CPU REQ%`.
        let share = |name: &str| {
            column
                .strip_prefix('%')
                .is_some_and(|c| c.starts_with(name))
                || (column.starts_with(name) && column.ends_with('%'))
        };
        let levels = if share("CPU") {
            self.cpu
        } else if share("MEM") {
            self.memory
        } else {
            return None;
        };
        Self::over(levels, *p, theme)
    }

    /// The style of `percent` against `(warn, critical)`, if it is over one.
    pub(crate) fn over((warn, critical): (i32, i32), percent: f64, theme: &Theme) -> Option<Style> {
        let of = |level: Style| {
            let mut s = Style::new().add_modifier(Modifier::BOLD);
            s.fg = level.fg;
            s
        };
        if percent >= f64::from(critical) {
            Some(of(theme.row_error))
        } else if percent >= f64::from(warn) {
            Some(of(theme.row_warn))
        } else {
            None
        }
    }
}

/// Truncate `s` to `max` display columns, ending with `…` when cut.
fn fit(s: &str, max: usize) -> (String, usize) {
    if s.width() <= max {
        return (s.to_owned(), s.len());
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(ch);
        w += cw;
    }
    let kept = out.len();
    if max > 0 {
        out.push('…');
    }
    (out, kept)
}

/// Write `text` at (x,y) inside `width` columns, `align`ed, with highlight ranges
/// (byte ranges in the *original* text) drawn using `hl`.
#[allow(clippy::too_many_arguments)]
fn put_cell(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    text: &str,
    align: Align,
    style: Style,
    hl_style: Style,
    ranges: &[Range<usize>],
) {
    let (shown, kept) = fit(text, usize::from(width));
    let tw = u16::try_from(shown.width()).unwrap_or(width).min(width);
    let pad = match align {
        Align::Left => 0,
        Align::Right => width - tw,
        Align::Center => (width - tw) / 2,
    };
    let mut cx = x + pad;
    let end = x + width;
    for (i, ch) in shown.char_indices() {
        if cx >= end {
            break;
        }
        let hit = i < kept && ranges.iter().any(|r| r.start <= i && i < r.end);
        let st = if hit { style.patch(hl_style) } else { style };
        let mut tmp = [0u8; 4];
        buf.set_stringn(cx, y, ch.encode_utf8(&mut tmp), usize::from(end - cx), st);
        cx += u16::try_from(ch.width().unwrap_or(0)).unwrap_or(0);
    }
}

impl StatefulWidget for ResourceTable<'_> {
    type State = TableState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut TableState) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        if state.natural.len() != self.columns.len() {
            state.relayout(self.columns, self.source, self.now);
        }
        let widths = match self.order {
            Some(order) => state.widths_of(order, area.width),
            None => state.column_widths(self.columns, self.wide, area.width),
        };
        let body_h = usize::from(area.height.saturating_sub(1));
        let len = self.source.len();
        state.fit_viewport(body_h, len);

        let base = if self.dim {
            Style::new().add_modifier(Modifier::DIM)
        } else {
            Style::new()
        };

        // Header.
        let mut x = area.x;
        for (n, (ci, w)) in widths.iter().enumerate() {
            let col = &self.columns[*ci];
            let w = (*w).min(area.right().saturating_sub(x));
            let sorted = self.sort.filter(|s| s.column == *ci);
            let st = if sorted.is_some() {
                self.theme.header_sorted
            } else {
                self.theme.header
            };
            let mut name = col.name.clone();
            if let Some(s) = sorted {
                name.push(s.dir.glyph());
            }
            put_cell(buf, x, area.y, w, &name, col.align, st, Style::new(), &[]);
            x += w + if n + 1 < widths.len() { GAP } else { 0 };
        }

        // Body: only rows in [offset, offset + body_h).
        let end = (state.offset + body_h).min(len);
        for (line, idx) in (state.offset..end).enumerate() {
            let Some(r) = self.source.get(idx) else { break };
            let y = area.y + 1 + u16::try_from(line).unwrap_or(0);
            let mut st = base.patch(self.theme.health_style(r.row.health));
            if r.marked {
                st = st.patch(self.theme.marked);
            }
            if idx == state.selected {
                st = st.patch(self.theme.selected);
                // Paint the whole line so the highlight is continuous.
                buf.set_style(Rect::new(area.x, y, area.width, 1), st);
            }
            let mut x = area.x;
            for (n, (ci, w)) in widths.iter().enumerate() {
                let w = (*w).min(area.right().saturating_sub(x));
                let empty = CellValue::Missing;
                let cell = r.row.cells.get(*ci).unwrap_or(&empty);
                let ranges: Vec<Range<usize>> = r
                    .highlights
                    .iter()
                    .filter(|h| h.column == *ci)
                    .map(|h| h.range.clone())
                    .collect();
                let align = self.columns[*ci].align;
                match cell {
                    CellValue::Text(s) => {
                        put_cell(buf, x, y, w, s, align, st, self.theme.match_, &ranges);
                    }
                    other => {
                        let s = other.display(self.now);
                        // The cursor line keeps its own colours.
                        let st = self
                            .levels
                            .style(&self.columns[*ci].name, other, self.theme)
                            .filter(|_| idx != state.selected)
                            .map_or(st, |level| st.patch(level));
                        put_cell(buf, x, y, w, &s, align, st, self.theme.match_, &ranges);
                    }
                }
                x += w + if n + 1 < widths.len() { GAP } else { 0 };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{ColumnKind, Gvr, Health, ObjectKey};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    pub(crate) fn cols() -> Vec<ColumnSpec> {
        vec![
            ColumnSpec::text("NAMESPACE"),
            ColumnSpec::text("NAME"),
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

    pub(crate) fn row(ns: &str, name: &str, restarts: i64, node: &str, health: Health) -> Row {
        Row {
            key: ObjectKey::new(Gvr::core("v1", "pods"), Some(ns.into()), name),
            cells: vec![
                CellValue::Text(ns.into()),
                CellValue::Text(name.into()),
                CellValue::Int(restarts),
                CellValue::Text(node.into()),
            ],
            health,
            labels: std::collections::BTreeMap::default(),
        }
    }

    struct Src(Vec<Row>);
    impl RowSource for Src {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn get(&self, i: usize) -> Option<RowRef<'_>> {
            self.0.get(i).map(|row| RowRef {
                row,
                marked: false,
                highlights: &[],
            })
        }
    }

    #[test]
    fn widths_flex_shrinks_name_first() {
        let cols = cols();
        let rows = Src(vec![row(
            "default",
            &"x".repeat(40),
            0,
            "node-1",
            Health::Ok,
        )]);
        let mut st = TableState::default();
        st.relayout(&cols, &rows, Timestamp::UNIX_EPOCH);
        let wide = st.column_widths(&cols, false, 200);
        assert_eq!(wide.len(), 3);
        assert_eq!(wide[1].1, 40);
        let narrow = st.column_widths(&cols, false, 50);
        assert_eq!(narrow.len(), 3);
        assert!(narrow[1].1 < 40 && narrow[1].1 >= MIN_FLEX);
        // very narrow: trailing columns dropped
        assert!(st.column_widths(&cols, false, 20).len() < 3);
        // wide mode adds the NODE column
        assert_eq!(st.column_widths(&cols, true, 200).len(), 4);
    }

    #[test]
    fn renders_only_viewport_rows_with_50k() {
        let cols = cols();
        let rows: Vec<Row> = (0..50_000)
            .map(|i| row("default", &format!("pod-{i:05}"), i % 7, "n1", Health::Ok))
            .collect();
        let src = Src(rows);
        let theme = Theme::default();
        let mut st = TableState::default();
        st.select(49_990, src.len());
        let started = std::time::Instant::now();
        st.relayout(&cols, &src, Timestamp::UNIX_EPOCH);
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| {
            let w = ResourceTable::new(&cols, &src, &theme, Timestamp::UNIX_EPOCH);
            f.render_stateful_widget(w, f.area(), &mut st);
        })
        .unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed.as_millis() < 500, "took {elapsed:?}");
        assert_eq!(st.offset() + st.page_size(), 49_991);
        let text = format!("{:?}", term.backend().buffer());
        assert!(text.contains("pod-49990"));
        assert!(!text.contains("pod-00000"));
    }

    #[test]
    fn select_and_scroll_clamp() {
        let mut st = TableState::default();
        st.select(10, 3);
        assert_eq!(st.selected(), 2);
        st.move_by(-5, 3);
        assert_eq!(st.selected(), 0);
        st.clamp(0);
        assert_eq!(st.selected(), 0);
    }

    #[test]
    fn usage_over_a_threshold_is_coloured() {
        let theme = Theme::default();
        let levels = UsageLevels {
            cpu: (50, 80),
            memory: (10, 20),
        };
        let fg = |column, p| {
            levels
                .style(column, &CellValue::Percent(p), &theme)
                .and_then(|s| s.fg)
        };
        assert_eq!(fg("%CPU/R", 49.0), None);
        assert_eq!(fg("%CPU/R", 50.0), theme.row_warn.fg);
        assert_eq!(fg("%CPU", 80.0), theme.row_error.fg);
        assert_eq!(fg("%MEM/L", 20.0), theme.row_error.fg);
        assert_eq!(fg("READY", 99.0), None);
    }
}
