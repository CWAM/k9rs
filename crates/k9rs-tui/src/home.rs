//! The placeholder screen shown until a cluster is connected.

use k9rs_core::{Action, ConnState, KeyCode};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::component::Component;

/// Header, empty body and footer.
#[derive(Debug, Default)]
pub struct Home {
    conn: ConnState,
}

impl Home {
    /// A new home screen in the disconnected state.
    pub fn new() -> Self {
        Self::default()
    }

    fn header_text(&self) -> &'static str {
        match self.conn {
            ConnState::Live => "k9rs — connected",
            _ => "k9rs — no cluster connected",
        }
    }
}

impl Component for Home {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::Key(k) if !k.ctrl && !k.alt && k.code == KeyCode::Char('q') => {
                vec![Action::Quit]
            }
            Action::ConnState(c) => {
                self.conn = c.clone();
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(self.header_text()).style(Style::new().add_modifier(Modifier::BOLD)),
            header,
        );
        frame.render_widget(Block::new().borders(Borders::TOP | Borders::BOTTOM), body);
        frame.render_widget(Paragraph::new("q to quit"), footer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::Key;
    use k9rs_testkit::render_to_string;

    #[test]
    fn placeholder_screen_snapshot() {
        let mut home = Home::new();
        let out = render_to_string(40, 8, |f| home.draw(f, f.area()));
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn q_quits() {
        let mut home = Home::new();
        assert_eq!(
            home.handle_action(&Action::Key(Key::new(KeyCode::Char('q')))),
            vec![Action::Quit]
        );
        assert!(
            home.handle_action(&Action::Key(Key::new(KeyCode::Char('x'))))
                .is_empty()
        );
    }

    #[test]
    fn header_reflects_connection() {
        let mut home = Home::new();
        home.handle_action(&Action::ConnState(ConnState::Live));
        let out = render_to_string(30, 3, |f| home.draw(f, f.area()));
        assert!(out.contains("connected"));
        assert!(!out.contains("no cluster"));
    }
}
