//! [`Component`] for [`TableView`]: actions, drawing, mouse and titles.

use std::collections::HashMap;
use std::sync::Arc;

use k9rs_config::state::ColumnLayout;
use k9rs_core::{Action, ConnState, Timestamp};
use k9rs_filter::FilterSpec;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::component::{Component, KeyHint, Selection};
use crate::input::MouseInput;
use crate::keymap::ids;
use crate::theme::Theme;
use crate::widgets::{ResourceTable, SortDir, SortIndicator};

use super::TableView;
use super::export::csv_line;
use super::render::View;

/// Rows per wheel notch.
const WHEEL_STEP: isize = 3;

impl Component for TableView {
    fn conn_state(&self) -> Option<ConnState> {
        self.conn.clone()
    }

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
            Action::ViewConn(gvr, c) if *gvr == self.gvr => {
                self.conn = Some(c.clone());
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

    fn refresh(&mut self) {
        self.poll_jobs();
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
