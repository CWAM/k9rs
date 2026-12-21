//! The TEA event loop.

use std::io;
use std::time::Duration;

use crossterm::event::EventStream;
use futures::StreamExt;
use k9rs_core::Action;
use ratatui::Terminal;
use ratatui::backend::Backend;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::{MissedTickBehavior, interval};

use crate::component::Component;
use crate::input::map_event;

/// How often `Action::Tick` fires (time-based columns re-format on this).
pub const TICK_RATE: Duration = Duration::from_secs(1);
/// Upper bound on redraws per second is `1 / RENDER_INTERVAL`.
pub const RENDER_INTERVAL: Duration = Duration::from_millis(33);

/// Owns the root component and drives the loop.
pub struct App {
    root: Box<dyn Component>,
    tx: UnboundedSender<Action>,
    rx: UnboundedReceiver<Action>,
    should_quit: bool,
    dirty: bool,
}

impl App {
    /// Create an app around a root component. The first frame is always drawn.
    pub fn new(root: Box<dyn Component>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            root,
            tx,
            rx,
            should_quit: false,
            dirty: true,
        }
    }

    /// A sender for injecting actions from other tasks (e.g. kube deltas).
    pub fn action_sender(&self) -> UnboundedSender<Action> {
        self.tx.clone()
    }

    /// True once `Action::Quit` has been processed.
    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// True if a redraw is pending.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Apply one action (and queue any follow-ups). Pure state transition:
    /// no I/O, so it is directly unit-testable.
    pub fn update(&mut self, action: &Action) {
        match action {
            Action::Quit => self.should_quit = true,
            Action::Tick => {}
            _ => self.dirty = true,
        }
        for follow_up in self.root.handle_action(action) {
            if follow_up == Action::Render {
                self.dirty = true;
            } else {
                // The receiver lives in `self`, so this cannot fail.
                let _ = self.tx.send(follow_up);
            }
        }
    }

    /// Draw if dirty.
    pub fn render<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> Result<(), B::Error> {
        if self.dirty {
            terminal.draw(|f| self.root.draw(f, f.area()))?;
            self.dirty = false;
        }
        Ok(())
    }

    /// Run until quit.
    pub async fn run<B>(&mut self, terminal: &mut Terminal<B>) -> io::Result<()>
    where
        B: Backend,
        io::Error: From<B::Error>,
    {
        let mut events = EventStream::new();
        let mut tick = interval(TICK_RATE);
        let mut render = interval(RENDER_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        render.set_missed_tick_behavior(MissedTickBehavior::Skip);

        while !self.should_quit {
            tokio::select! {
                ev = events.next() => match ev {
                    Some(Ok(ev)) => if let Some(a) = map_event(&ev) { self.update(&a); },
                    Some(Err(e)) => return Err(e),
                    None => break,
                },
                Some(a) = self.rx.recv() => self.update(&a),
                _ = tick.tick() => self.update(&Action::Tick),
                _ = render.tick() => self.render(terminal)?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::Home;
    use k9rs_core::{Key, KeyCode};
    use ratatui::backend::TestBackend;

    #[test]
    fn quit_key_sets_flag_via_follow_up() {
        let mut app = App::new(Box::new(Home::new()));
        app.update(&Action::Key(Key::new(KeyCode::Char('q'))));
        assert!(!app.should_quit());
        let queued = app.rx.try_recv().unwrap();
        app.update(&queued);
        assert!(app.should_quit());
    }

    #[test]
    fn renders_only_when_dirty() {
        let mut app = App::new(Box::new(Home::new()));
        let mut term = Terminal::new(TestBackend::new(20, 4)).unwrap();
        assert!(app.is_dirty());
        app.render(&mut term).unwrap();
        assert!(!app.is_dirty());
        app.update(&Action::Tick);
        assert!(!app.is_dirty());
        app.update(&Action::Resize(20, 4));
        assert!(app.is_dirty());
    }
}
