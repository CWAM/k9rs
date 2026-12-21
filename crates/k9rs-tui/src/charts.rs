//! Metric charts: bounded histories, compact sparklines, braille line charts with
//! `Quantity`-formatted axes, and the two views built on them.
//!
//! * [`MetricHistory`] — a ring buffer of `(timestamp, value)` with fixed capacity.
//! * [`sparkline`] / [`spark_glyph`] — the 8-level block glyphs (`▁▂▃▄▅▆▇█`).
//! * [`CellSparkline`] — a one-row sparkline widget for table cells.
//! * [`LineChart`] — a braille line chart; axis labels come from [`AxisFormat`].
//! * [`PulseView`] — a grid of small live charts (k9s "pulses"), fed by [`PulseView::record`].
//! * [`CapacityView`] — the [`CapacityReport`] as totals gauges plus node and
//!   namespace tables, fed by [`CapacityView::set_report`].
//!
//! Nothing here talks to the cluster; the application feeds the views.

use std::collections::VecDeque;

use k9rs_core::{Align, ColumnSpec, Quantity, Row, Timestamp};
use k9rs_resources::capacity::CapacityReport;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, Cell, Chart, Dataset, Gauge, GraphType, Row as TableRow, Table, Widget,
};

use crate::theme::Theme;

/// The eight sparkline levels, lowest first.
pub const SPARK_LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// A bounded history of `(timestamp, value)` samples. Pushing past the capacity
/// drops the oldest sample. Non-finite values are ignored.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricHistory {
    capacity: usize,
    points: VecDeque<(Timestamp, f64)>,
}

impl MetricHistory {
    /// An empty history holding at most `capacity` samples (at least one).
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            capacity,
            points: VecDeque::with_capacity(capacity),
        }
    }

    /// Append a sample, evicting the oldest one when full. NaN and infinities are dropped.
    pub fn push(&mut self, at: Timestamp, value: f64) {
        if !value.is_finite() {
            return;
        }
        if self.points.len() == self.capacity {
            self.points.pop_front();
        }
        self.points.push_back((at, value));
    }

    /// Maximum number of samples kept.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of samples currently held.
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// `true` when no sample has been pushed (or all were evicted, which cannot happen).
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// The most recent value.
    pub fn latest(&self) -> Option<f64> {
        self.points.back().map(|(_, v)| *v)
    }

    /// The largest value held.
    pub fn max(&self) -> Option<f64> {
        self.values().reduce(f64::max)
    }

    /// Values, oldest first.
    pub fn values(&self) -> impl DoubleEndedIterator<Item = f64> + '_ {
        self.points.iter().map(|(_, v)| *v)
    }

    /// Samples, oldest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (Timestamp, f64)> + '_ {
        self.points.iter().copied()
    }
}

/// The glyph for `value` on a scale that tops out at `max`.
///
/// Values at or below zero, and any input when `max` is not positive, map to the
/// lowest level; values above `max` map to the highest.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn spark_glyph(value: f64, max: f64) -> char {
    if !value.is_finite() || !max.is_finite() || max <= 0.0 {
        return SPARK_LEVELS[0];
    }
    let ratio = (value / max).clamp(0.0, 1.0);
    let level = (ratio * 7.0).round() as usize;
    SPARK_LEVELS[level.min(SPARK_LEVELS.len() - 1)]
}

/// A `width`-character sparkline of the newest `width` values, right-aligned
/// (newest on the right) and padded on the left with spaces. The scale tops out
/// at `max`, or at the largest shown value when `max` is `None`.
#[must_use]
pub fn sparkline(values: &[f64], width: usize, max: Option<f64>) -> String {
    if width == 0 {
        return String::new();
    }
    let tail = &values[values.len().saturating_sub(width)..];
    let top = max.unwrap_or_else(|| tail.iter().copied().fold(0.0, f64::max));
    let mut out = " ".repeat(width - tail.len());
    out.extend(tail.iter().map(|v| spark_glyph(*v, top)));
    out
}

/// A one-row sparkline for table cells. Draws only the first row of `area`.
#[derive(Debug, Clone, PartialEq)]
pub struct CellSparkline<'a> {
    values: &'a [f64],
    max: Option<f64>,
    style: Style,
}

impl<'a> CellSparkline<'a> {
    /// A sparkline over `values` (oldest first) with an automatic scale.
    pub fn new(values: &'a [f64]) -> Self {
        Self {
            values,
            max: None,
            style: Style::default(),
        }
    }

    /// Fix the top of the scale instead of auto-scaling.
    #[must_use]
    pub fn max(mut self, max: f64) -> Self {
        self.max = Some(max);
        self
    }

    /// Style of the glyphs.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }
}

impl Widget for CellSparkline<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 || area.width == 0 {
            return;
        }
        let width = usize::from(area.width);
        let text = sparkline(self.values, width, self.max);
        buf.set_stringn(area.x, area.y, text, width, self.style);
    }
}

/// How axis labels and table values are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisFormat {
    /// Cores, shown like `Quantity::format_cpu` (`250m`, `1.5`).
    Cpu,
    /// Bytes, shown like `Quantity::format_mem` (`512Mi`, `1.5Gi`).
    Memory,
    /// Whole counts (`12`).
    Count,
    /// Percentages (`42%`).
    Percent,
}

impl AxisFormat {
    /// Format one value in this unit.
    #[must_use]
    pub fn format(self, value: f64) -> String {
        match self {
            Self::Cpu => Quantity::from_nano(to_i128(value * 1e9)).format_cpu(),
            Self::Memory => Quantity::from_units(to_i128(value)).format_mem(),
            Self::Count => to_i128(value).to_string(),
            Self::Percent => format!("{}%", to_i128(value)),
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn to_i128(value: f64) -> i128 {
    if value.is_finite() {
        value.round() as i128
    } else {
        0
    }
}

/// A braille line chart of a [`MetricHistory`]. The x axis is seconds since the
/// oldest sample, ending at `now`; the y axis runs from zero to 110 % of the
/// largest value (or to 1 when every value is zero).
#[derive(Debug, Clone)]
pub struct LineChart<'a> {
    points: Vec<(f64, f64)>,
    x_span: f64,
    y_max: f64,
    format: AxisFormat,
    block: Option<Block<'a>>,
    style: Style,
}

impl<'a> LineChart<'a> {
    /// Chart `history`, labelling the y axis with `format`.
    pub fn new(history: &MetricHistory, format: AxisFormat) -> Self {
        let points: Vec<(f64, f64)> = match history.iter().next() {
            Some((first, _)) => history
                .iter()
                .map(|(t, v)| (t.duration_since(first).as_secs_f64(), v))
                .collect(),
            None => Vec::new(),
        };
        let x_span = points.last().map_or(1.0, |p| p.0.max(1.0));
        let y_max = match history.max() {
            Some(m) if m > 0.0 => m * 1.1,
            _ => 1.0,
        };
        Self {
            points,
            x_span,
            y_max,
            format,
            block: None,
            style: Style::default(),
        }
    }

    /// Wrap the chart in a block (border and title).
    #[must_use]
    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }

    /// Style of the line.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }
}

impl Widget for LineChart<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let dataset = Dataset::default()
            .marker(Marker::Braille)
            .graph_type(GraphType::Line)
            .style(self.style)
            .data(&self.points);
        let x_labels = [format!("-{:.0}s", self.x_span), "now".to_owned()];
        let y_labels = [0.0, self.y_max / 2.0, self.y_max].map(|v| self.format.format(v));
        let mut chart = Chart::new(vec![dataset])
            .x_axis(Axis::default().bounds([0.0, self.x_span]).labels(x_labels))
            .y_axis(Axis::default().bounds([0.0, self.y_max]).labels(y_labels));
        if let Some(block) = self.block {
            chart = chart.block(block);
        }
        Widget::render(chart, area, buf);
    }
}

/// One usage/health reading for the pulse grid. Counts are per refresh.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PulseSample {
    /// Cluster CPU usage in cores.
    pub cpu_cores: f64,
    /// Cluster memory usage in bytes.
    pub memory_bytes: f64,
    /// Pods in phase `Running`.
    pub pods_running: u32,
    /// Pods in phase `Pending`.
    pub pods_pending: u32,
    /// Pods in phase `Failed`.
    pub pods_failed: u32,
    /// Deployments with all replicas ready.
    pub deployments_ready: u32,
    /// All deployments.
    pub deployments_total: u32,
    /// Events of type `Warning` in the last window.
    pub warning_events: u32,
}

/// The k9s-style pulse grid: CPU, memory, pods, deployments and warning events,
/// each a small live chart with its current value in the header.
#[derive(Debug, Clone)]
pub struct PulseView {
    cpu: MetricHistory,
    memory: MetricHistory,
    running: MetricHistory,
    pending: MetricHistory,
    failed: MetricHistory,
    deployments: MetricHistory,
    events: MetricHistory,
    latest: Option<PulseSample>,
}

impl PulseView {
    /// A pulse grid keeping `capacity` samples per chart.
    pub fn new(capacity: usize) -> Self {
        Self {
            cpu: MetricHistory::new(capacity),
            memory: MetricHistory::new(capacity),
            running: MetricHistory::new(capacity),
            pending: MetricHistory::new(capacity),
            failed: MetricHistory::new(capacity),
            deployments: MetricHistory::new(capacity),
            events: MetricHistory::new(capacity),
            latest: None,
        }
    }

    /// Record one refresh taken at `at`.
    pub fn record(&mut self, at: Timestamp, sample: PulseSample) {
        self.cpu.push(at, sample.cpu_cores);
        self.memory.push(at, sample.memory_bytes);
        self.running.push(at, f64::from(sample.pods_running));
        self.pending.push(at, f64::from(sample.pods_pending));
        self.failed.push(at, f64::from(sample.pods_failed));
        self.deployments
            .push(at, f64::from(sample.deployments_ready));
        self.events.push(at, f64::from(sample.warning_events));
        self.latest = Some(sample);
    }

    /// The most recent sample, if any was recorded.
    pub fn latest(&self) -> Option<PulseSample> {
        self.latest
    }

    /// Draw the grid into `area`: CPU, MEM and PODS on the top row,
    /// DEPLOYMENTS and EVENTS below.
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [top, bottom] = Layout::vertical([Constraint::Ratio(1, 2); 2]).areas(area);
        let [cpu, mem, pods] = Layout::horizontal([Constraint::Ratio(1, 3); 3]).areas(top);
        let [deploy, events] = Layout::horizontal([Constraint::Ratio(1, 2); 2]).areas(bottom);
        let s = self.latest.unwrap_or_default();
        let have = self.latest.is_some();
        let dash = |text: String| if have { text } else { "-".to_owned() };

        let inner = tile(frame, cpu, theme, "CPU");
        series_tile(
            frame,
            inner,
            theme,
            &dash(AxisFormat::Cpu.format(s.cpu_cores)),
            &self.cpu,
            AxisFormat::Cpu,
        );

        let inner = tile(frame, mem, theme, "MEMORY");
        series_tile(
            frame,
            inner,
            theme,
            &dash(AxisFormat::Memory.format(s.memory_bytes)),
            &self.memory,
            AxisFormat::Memory,
        );

        let inner = tile(frame, pods, theme, "PODS");
        let header = dash(format!(
            "run {}  pend {}  fail {}",
            s.pods_running, s.pods_pending, s.pods_failed
        ));
        let (_, body) = split_header(frame, inner, theme, &header);
        let rows = [
            ("R ", &self.running),
            ("P ", &self.pending),
            ("F ", &self.failed),
        ];
        for (i, (label, history)) in rows.iter().enumerate() {
            let Ok(offset) = u16::try_from(i) else { break };
            if offset >= body.height {
                break;
            }
            let row = Rect {
                y: body.y + offset,
                height: 1,
                ..body
            };
            let [lbl, spark] =
                Layout::horizontal([Constraint::Length(2), Constraint::Min(0)]).areas(row);
            frame.render_widget(Span::styled(*label, theme.label), lbl);
            let values: Vec<f64> = history.values().collect();
            frame.render_widget(CellSparkline::new(&values).style(theme.value), spark);
        }

        let inner = tile(frame, deploy, theme, "DEPLOYMENTS");
        series_tile(
            frame,
            inner,
            theme,
            &dash(format!(
                "ready {}/{}",
                s.deployments_ready, s.deployments_total
            )),
            &self.deployments,
            AxisFormat::Count,
        );

        let inner = tile(frame, events, theme, "WARNING EVENTS");
        series_tile(
            frame,
            inner,
            theme,
            &dash(format!("{}", s.warning_events)),
            &self.events,
            AxisFormat::Count,
        );
    }
}

/// Draw a bordered tile and return its inner area.
fn tile(frame: &mut Frame, area: Rect, theme: &Theme, title: &str) -> Rect {
    let block = Block::bordered()
        .border_style(theme.border)
        .title(Span::styled(format!(" {title} "), theme.title));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

/// Draw the header line of a tile; returns `(header, remaining body)`.
fn split_header(frame: &mut Frame, inner: Rect, theme: &Theme, text: &str) -> (Rect, Rect) {
    let [head, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    frame.render_widget(Span::styled(text.to_owned(), theme.value), head);
    (head, body)
}

/// Header plus a chart (braille when there is room, one sparkline row otherwise).
fn series_tile(
    frame: &mut Frame,
    inner: Rect,
    theme: &Theme,
    header: &str,
    history: &MetricHistory,
    format: AxisFormat,
) {
    let (_, body) = split_header(frame, inner, theme, header);
    if body.height >= 4 {
        frame.render_widget(LineChart::new(history, format).style(theme.value), body);
    } else if body.height >= 1 {
        let row = Rect { height: 1, ..body };
        let values: Vec<f64> = history.values().collect();
        frame.render_widget(CellSparkline::new(&values).style(theme.value), row);
    }
}

/// The capacity report: a cluster totals box with CPU and memory gauges, then
/// the node table and the namespace table.
#[derive(Debug, Clone)]
pub struct CapacityView {
    report: CapacityReport,
}

impl CapacityView {
    /// A view over `report`.
    pub fn new(report: CapacityReport) -> Self {
        Self { report }
    }

    /// Replace the report shown.
    pub fn set_report(&mut self, report: CapacityReport) {
        self.report = report;
    }

    /// The report shown.
    pub fn report(&self) -> &CapacityReport {
        &self.report
    }

    /// Draw the view into `area`.
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [totals, nodes, namespaces] = Layout::vertical([
            Constraint::Length(4),
            Constraint::Ratio(3, 5),
            Constraint::Min(3),
        ])
        .areas(area);

        let block = Block::bordered()
            .border_style(theme.border)
            .title(Span::styled(" Cluster totals ", theme.title));
        let inner = block.inner(totals);
        frame.render_widget(block, totals);
        let [cpu_row, mem_row] = Layout::vertical([Constraint::Length(1); 2]).areas(inner);

        let t = self.report.totals;
        let req = t.requests.percent_of(t.allocatable);
        gauge(
            frame,
            cpu_row,
            theme,
            "CPU",
            req.cpu,
            &format!(
                "{} / {}",
                AxisFormat::Cpu.format(t.requests.cpu.as_f64()),
                AxisFormat::Cpu.format(t.allocatable.cpu.as_f64())
            ),
        );
        gauge(
            frame,
            mem_row,
            theme,
            "MEM",
            req.memory,
            &format!(
                "{} / {}",
                AxisFormat::Memory.format(t.requests.memory.as_f64()),
                AxisFormat::Memory.format(t.allocatable.memory.as_f64())
            ),
        );

        let node_cols = CapacityReport::node_columns();
        let node_table = report_table(
            &node_cols,
            &self.report.node_rows(),
            " Nodes ",
            theme,
            Timestamp::now(),
        );
        frame.render_widget(node_table, nodes);

        let ns_cols = CapacityReport::namespace_columns();
        let ns_table = report_table(
            &ns_cols,
            &self.report.namespace_rows(),
            " Namespaces ",
            theme,
            Timestamp::now(),
        );
        frame.render_widget(ns_table, namespaces);
    }
}

/// One labelled requests-of-allocatable gauge. `percent` is clamped for the bar;
/// `text` is the label after the percentage.
fn gauge(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    name: &str,
    percent: Option<f64>,
    text: &str,
) {
    let pct = percent.filter(|p| p.is_finite());
    let ratio = pct.map_or(0.0, |p| (p / 100.0).clamp(0.0, 1.0));
    let style = if pct.is_some_and(|p| p > 100.0) {
        theme.row_error
    } else {
        theme.row_ok
    };
    let label = match pct {
        Some(p) => format!("{name} req {p:.0}%  {text}"),
        None => format!("{name} req -  {text}"),
    };
    let gauge = Gauge::default()
        .ratio(ratio)
        .label(Span::styled(label, theme.value))
        .gauge_style(style);
    frame.render_widget(gauge, area);
}

/// A bordered table of report columns and rows.
fn report_table<'a>(
    columns: &[ColumnSpec],
    rows: &[Row],
    title: &'a str,
    theme: &Theme,
    now: Timestamp,
) -> Table<'a> {
    let widths: Vec<Constraint> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if i == 0 {
                Constraint::Min(12)
            } else {
                // Header width plus the column gap, never narrower than a value needs.
                let w = u16::try_from(c.name.len() + 1).unwrap_or(9);
                Constraint::Length(w.max(6))
            }
        })
        .collect();
    let header = TableRow::new(columns.iter().map(|c| {
        let line = match c.align {
            Align::Right => Line::from(c.name.clone()).right_aligned(),
            _ => Line::from(c.name.clone()),
        };
        Cell::from(line)
    }))
    .style(theme.header);
    let body: Vec<TableRow> = rows
        .iter()
        .map(|row| {
            let cells = row.cells.iter().zip(columns).map(|(cell, spec)| {
                let text = cell.display(now);
                let line = match spec.align {
                    Align::Right => Line::from(text).right_aligned(),
                    _ => Line::from(text),
                };
                Cell::from(line)
            });
            TableRow::new(cells).style(theme.health_style(row.health))
        })
        .collect();
    Table::new(body, widths)
        .header(header)
        .block(
            Block::bordered()
                .border_style(theme.border)
                .title(Span::styled(title, theme.title)),
        )
        .style(theme.body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_700_000_000 + secs).expect("valid timestamp")
    }

    #[test]
    fn ring_buffer_evicts_oldest_and_keeps_order() {
        let mut h = MetricHistory::new(3);
        assert!(h.is_empty());
        for (secs, value) in [(0, 0.0), (1, 1.0), (2, 2.0), (3, 3.0), (4, 4.0)] {
            h.push(at(secs), value);
        }
        assert_eq!(h.len(), 3);
        assert_eq!(h.capacity(), 3);
        assert_eq!(h.values().collect::<Vec<_>>(), vec![2.0, 3.0, 4.0]);
        assert_eq!(h.latest(), Some(4.0));
        assert_eq!(h.max(), Some(4.0));
        assert_eq!(h.iter().next(), Some((at(2), 2.0)));
    }

    #[test]
    fn ring_buffer_capacity_is_at_least_one_and_ignores_non_finite() {
        let mut h = MetricHistory::new(0);
        assert_eq!(h.capacity(), 1);
        h.push(at(0), f64::NAN);
        h.push(at(1), f64::INFINITY);
        assert!(h.is_empty());
        h.push(at(2), 1.0);
        h.push(at(3), 2.0);
        assert_eq!(h.values().collect::<Vec<_>>(), vec![2.0]);
    }

    #[test]
    fn spark_glyphs_map_linearly_and_clamp() {
        assert_eq!(spark_glyph(0.0, 8.0), '▁');
        assert_eq!(spark_glyph(8.0, 8.0), '█');
        assert_eq!(spark_glyph(4.0, 8.0), '▅', "3.5 rounds up to level 4");
        assert_eq!(spark_glyph(100.0, 8.0), '█', "above max clamps to top");
        assert_eq!(spark_glyph(-3.0, 8.0), '▁', "below zero clamps to bottom");
        assert_eq!(spark_glyph(5.0, 0.0), '▁', "non-positive scale");
        assert_eq!(spark_glyph(f64::NAN, 8.0), '▁');
        let all: String = (0..=7).map(|i| spark_glyph(f64::from(i), 7.0)).collect();
        assert_eq!(all, "▁▂▃▄▅▆▇█");
    }

    #[test]
    fn sparkline_is_right_aligned_and_auto_scaled() {
        // top = 4: 1 -> level 2 (▃), 2 -> level 4 (▅), 4 -> level 7 (█); two pad spaces.
        assert_eq!(sparkline(&[1.0, 2.0, 4.0], 5, None), "  ▃▅█");
        assert_eq!(sparkline(&[1.0, 2.0, 4.0], 5, None).chars().count(), 5);
        assert_eq!(sparkline(&[0.0, 4.0, 8.0, 2.0], 2, None), "█▃");
        assert_eq!(sparkline(&[1.0, 2.0], 2, Some(4.0)), "▃▅");
        assert_eq!(sparkline(&[], 3, None), "   ");
        assert_eq!(sparkline(&[1.0], 0, None), "");
    }

    #[test]
    fn axis_formats_use_quantity_formatters() {
        assert_eq!(AxisFormat::Cpu.format(0.25), "250m");
        assert_eq!(AxisFormat::Cpu.format(1.5), "1.5");
        assert_eq!(AxisFormat::Memory.format(512.0 * 1024.0 * 1024.0), "512Mi");
        assert_eq!(AxisFormat::Count.format(3.4), "3");
        assert_eq!(AxisFormat::Percent.format(41.6), "42%");
    }

    #[test]
    fn cell_sparkline_renders_into_one_row() {
        let values = [1.0, 2.0, 3.0];
        let out = k9rs_testkit::render_to_string(6, 2, |f| {
            f.render_widget(CellSparkline::new(&values).max(3.0), Rect::new(0, 0, 6, 1));
        });
        let first = out.lines().next().unwrap_or_default();
        // max 3: 1 -> level 2 (▃), 2 -> level 5 (▆), 3 -> level 7 (█); three pad spaces.
        assert_eq!(first, "   ▃▆█");
    }

    #[test]
    fn pulse_view_tracks_latest_and_history() {
        let mut p = PulseView::new(4);
        assert_eq!(p.latest(), None);
        p.record(
            at(0),
            PulseSample {
                pods_running: 3,
                ..PulseSample::default()
            },
        );
        p.record(
            at(1),
            PulseSample {
                pods_running: 5,
                warning_events: 2,
                ..PulseSample::default()
            },
        );
        assert_eq!(p.latest().map(|s| s.pods_running), Some(5));
        assert_eq!(p.running.values().collect::<Vec<_>>(), vec![3.0, 5.0]);
        assert_eq!(p.events.latest(), Some(2.0));
    }

    fn fixture_report() -> CapacityReport {
        let nodes = [
            json!({"metadata": {"name": "node-a"}, "status": {"allocatable": {"cpu": "4", "memory": "8Gi", "pods": "110"}}}),
            json!({"metadata": {"name": "node-b"}, "status": {"allocatable": {"cpu": "2", "memory": "4Gi", "pods": "110"}}}),
        ];
        let pods = [
            json!({
                "metadata": {"namespace": "shop", "name": "web-1"},
                "spec": {"nodeName": "node-a", "containers": [
                    {"resources": {"requests": {"cpu": "1", "memory": "1Gi"}, "limits": {"cpu": "2", "memory": "2Gi"}}}
                ]},
                "status": {"phase": "Running"}
            }),
            json!({
                "metadata": {"namespace": "shop", "name": "db-0"},
                "spec": {"nodeName": "node-b", "containers": [
                    {"resources": {"requests": {"cpu": "500m", "memory": "2Gi"}}}
                ]},
                "status": {"phase": "Running"}
            }),
            json!({
                "metadata": {"namespace": "batch", "name": "etl-1"},
                "spec": {"nodeName": "node-b", "containers": [
                    {"resources": {"requests": {"cpu": "1500m", "memory": "1Gi"}}}
                ]},
                "status": {"phase": "Running"}
            }),
        ];
        CapacityReport::build(&nodes, &pods, None)
    }

    #[test]
    fn pulse_view_snapshot() {
        let mut p = PulseView::new(20);
        for i in 0..12u32 {
            p.record(
                at(i64::from(i) * 15),
                PulseSample {
                    cpu_cores: 0.2 + f64::from(i) * 0.05,
                    memory_bytes: f64::from(i + 1) * 256.0 * 1024.0 * 1024.0,
                    pods_running: 40 + i,
                    pods_pending: i % 3,
                    pods_failed: u32::from(i == 11),
                    deployments_ready: 7 + i % 2,
                    deployments_total: 8,
                    warning_events: (i * 7) % 5,
                },
            );
        }
        let theme = Theme::default();
        let out = k9rs_testkit::render_to_string(90, 20, |f| {
            p.draw(f, f.area(), &theme);
        });
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn capacity_view_snapshot() {
        let view = CapacityView::new(fixture_report());
        let theme = Theme::default();
        let out = k9rs_testkit::render_to_string(150, 22, |f| {
            view.draw(f, f.area(), &theme);
        });
        k9rs_testkit::insta::assert_snapshot!(out);
    }
}
