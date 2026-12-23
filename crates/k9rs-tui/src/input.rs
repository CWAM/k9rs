//! Maps crossterm events to terminal-agnostic [`Action`]s.

use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode as CtCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use k9rs_core::{Action, Key, KeyCode, MouseAction};

/// Convert a crossterm key event. Release/repeat events (Windows) yield `None`.
pub fn map_key(ev: KeyEvent) -> Option<Key> {
    if ev.kind != KeyEventKind::Press {
        return None;
    }
    let code = match ev.code {
        CtCode::Char(c) => KeyCode::Char(c),
        CtCode::Enter => KeyCode::Enter,
        CtCode::Esc => KeyCode::Esc,
        CtCode::Tab => KeyCode::Tab,
        CtCode::Backspace => KeyCode::Backspace,
        CtCode::Up => KeyCode::Up,
        CtCode::Down => KeyCode::Down,
        CtCode::Left => KeyCode::Left,
        CtCode::Right => KeyCode::Right,
        CtCode::PageUp => KeyCode::PageUp,
        CtCode::PageDown => KeyCode::PageDown,
        CtCode::Home => KeyCode::Home,
        CtCode::End => KeyCode::End,
        CtCode::F(n) => KeyCode::F(n),
        _ => return None,
    };
    Some(Key {
        code,
        ctrl: ev.modifiers.contains(KeyModifiers::CONTROL),
        alt: ev.modifiers.contains(KeyModifiers::ALT),
        shift: ev.modifiers.contains(KeyModifiers::SHIFT),
    })
}

/// A mouse event reduced to what the UI uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseInput {
    /// Left click at (column, row).
    Click {
        /// Column.
        col: u16,
        /// Row.
        row: u16,
    },
    /// Wheel up.
    ScrollUp,
    /// Wheel down.
    ScrollDown,
}

/// Longest pause between the two clicks of a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Tells a double click from two clicks. Views ask it with the row clicked.
#[derive(Debug, Default)]
pub struct DoubleClick(Option<(usize, Instant)>);

impl DoubleClick {
    /// Note a click on `row`; `true` when it completes a double click.
    pub fn click(&mut self, row: usize) -> bool {
        self.click_at(row, Instant::now())
    }

    fn click_at(&mut self, row: usize, now: Instant) -> bool {
        let double = self
            .0
            .take()
            .is_some_and(|(r, t)| r == row && now.duration_since(t) <= DOUBLE_CLICK);
        if !double {
            self.0 = Some((row, now));
        }
        double
    }
}

/// Convert a crossterm mouse event.
pub fn map_mouse(ev: MouseEvent) -> Option<MouseInput> {
    match ev.kind {
        MouseEventKind::Down(MouseButton::Left) => Some(MouseInput::Click {
            col: ev.column,
            row: ev.row,
        }),
        MouseEventKind::ScrollUp => Some(MouseInput::ScrollUp),
        MouseEventKind::ScrollDown => Some(MouseInput::ScrollDown),
        _ => None,
    }
}

/// Convert a crossterm event into an [`Action`]. `Ctrl-C` always becomes
/// [`Action::Quit`]; resizes become [`Action::Resize`].
pub fn map_event(ev: &Event) -> Option<Action> {
    match ev {
        Event::Key(k) => {
            let key = map_key(*k)?;
            if key.ctrl && key.code == KeyCode::Char('c') {
                Some(Action::Quit)
            } else {
                Some(Action::Key(key))
            }
        }
        Event::Resize(w, h) => Some(Action::Resize(*w, *h)),
        Event::Paste(text) => Some(Action::Paste(text.clone())),
        Event::Mouse(m) => map_mouse(*m).map(|m| {
            Action::Mouse(match m {
                MouseInput::Click { col, row } => MouseAction::Click { col, row },
                MouseInput::ScrollUp => MouseAction::ScrollUp,
                MouseInput::ScrollDown => MouseAction::ScrollDown,
            })
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_clicks_need_the_same_row_and_little_time() {
        let t = Instant::now();
        let mut d = DoubleClick::default();
        assert!(!d.click_at(1, t));
        assert!(d.click_at(1, t + DOUBLE_CLICK));
        // A third click starts over.
        assert!(!d.click_at(1, t + DOUBLE_CLICK));
        assert!(!d.click_at(2, t + DOUBLE_CLICK));
        assert!(!d.click_at(2, t + DOUBLE_CLICK * 3));
    }

    #[test]
    fn ctrl_c_quits() {
        let ev = Event::Key(KeyEvent::new(CtCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(map_event(&ev), Some(Action::Quit));
    }

    #[test]
    fn paste_and_mouse_become_actions() {
        assert_eq!(
            map_event(&Event::Paste("a\nb".into())),
            Some(Action::Paste("a\nb".into()))
        );
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            map_event(&Event::Mouse(click)),
            Some(Action::Mouse(MouseAction::Click { col: 3, row: 4 }))
        );
        let moved = MouseEvent {
            kind: MouseEventKind::Moved,
            ..click
        };
        assert_eq!(map_event(&Event::Mouse(moved)), None);
    }

    #[test]
    fn plain_key_and_resize() {
        let ev = Event::Key(KeyEvent::new(CtCode::Char('q'), KeyModifiers::NONE));
        assert_eq!(
            map_event(&ev),
            Some(Action::Key(Key::new(KeyCode::Char('q'))))
        );
        assert_eq!(
            map_event(&Event::Resize(80, 24)),
            Some(Action::Resize(80, 24))
        );
    }
}
