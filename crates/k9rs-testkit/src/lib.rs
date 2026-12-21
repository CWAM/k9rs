//! Test helpers shared by all crates (dev-dependency only).
//!
//! * [`render_to_string`] – draw into a `TestBackend` and return the buffer as text,
//!   ready for `insta::assert_snapshot!`.
//! * [`fake_api`] – a `kube::Client` backed by a mocked `tower::Service`.

pub mod fake_api;

/// Re-exported so crates only need `k9rs-testkit` for snapshot testing.
pub use insta;

use ratatui::backend::TestBackend;
use ratatui::{Frame, Terminal};

/// Render once at `width` x `height` and return the screen, one line per row
/// (trailing spaces trimmed so snapshots stay stable under editors).
pub fn render_to_string(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
    terminal.draw(draw).expect("draw");
    let buffer = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(height));
    for y in 0..buffer.area.height {
        let mut line = String::new();
        for x in 0..buffer.area.width {
            line.push_str(buffer[(x, y)].symbol());
        }
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::widgets::Paragraph;

    #[test]
    fn renders_text() {
        let s = render_to_string(10, 2, |f| f.render_widget(Paragraph::new("hi"), f.area()));
        assert_eq!(s, "hi\n");
    }
}
