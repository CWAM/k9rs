//! [`Component`] for [`LogView`]: actions, drawing, mouse and hints.

use std::time::Duration;

use k9rs_core::Action;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;

use crate::component::{Component, KeyHint};
use crate::input::MouseInput;

use super::LogView;

const WHEEL_STEP: usize = 3;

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
