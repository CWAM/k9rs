//! Laying out the visible lines, the source list and the status line.

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::log_json::{self, LevelFilter};
use crate::theme::Theme;

use super::{LogStatus, LogView};

/// Stable palette for source prefixes. See [`source_style`].
const SOURCE_PALETTE_LEN: usize = 6;

/// One laid-out terminal cell.
struct Cell {
    ch: char,
    width: usize,
    style: Style,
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

impl LogView {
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
    pub(super) fn visible_rows(&self, height: usize, width: usize) -> Vec<Line<'static>> {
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
    pub(super) fn source_rows(&self, height: usize, cur: usize) -> Vec<Line<'static>> {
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

    pub(super) fn status_line(&self) -> Line<'static> {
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
