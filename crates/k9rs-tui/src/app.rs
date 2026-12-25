//! The TEA event loop.

use std::io;
use std::time::Duration;

use crossterm::event::{Event, EventStream};
use futures::StreamExt;
use k9rs_core::Action;
use ratatui::Terminal;
use ratatui::backend::Backend;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::{MissedTickBehavior, interval};

use crate::component::Component;
use crate::input::{map_event, map_mouse};

/// How often `Action::Tick` fires (time-based columns re-format on this).
pub const TICK_RATE: Duration = Duration::from_secs(1);
/// Default upper bound on redraws per second is `1 / RENDER_INTERVAL`.
pub const RENDER_INTERVAL: Duration = Duration::from_millis(33);

/// The time between frames at `fps` frames per second.
fn frame_interval(fps: u16) -> Duration {
    Duration::from_secs(1) / u32::from(fps.clamp(1, 120))
}

type SuspendJob = Box<dyn FnOnce() + Send>;

/// Hands blocking work that needs the real terminal (an editor, a shell, a
/// plugin) to the event loop. See [`App::suspender`].
#[derive(Clone)]
pub struct Suspender {
    tx: UnboundedSender<SuspendJob>,
}

impl Suspender {
    /// Run `f` with the terminal restored to cooked mode on the main screen and
    /// terminal input paused, then re-enter the TUI and redraw everything
    /// (also after a resize that happened meanwhile, k9s #4425). `None` if the
    /// event loop is gone.
    pub async fn run<R: Send + 'static>(
        &self,
        f: impl FnOnce() -> R + Send + 'static,
    ) -> Option<R> {
        let (done, wait) = tokio::sync::oneshot::channel();
        let job: SuspendJob = Box::new(move || {
            // The receiver only disappears if the caller was cancelled.
            let _ = done.send(f());
        });
        self.tx.send(job).ok()?;
        wait.await.ok()
    }
}

/// Options the running [`App`] can take over (`ui.reactive`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveOptions {
    /// Cap on redraws per second.
    pub fps: u16,
    /// Capture the mouse.
    pub mouse: bool,
    /// Keep running on Ctrl-C.
    pub no_exit_on_ctrl_c: bool,
}

impl Default for LiveOptions {
    fn default() -> Self {
        Self {
            fps: 30,
            mouse: false,
            no_exit_on_ctrl_c: false,
        }
    }
}

/// Sends [`LiveOptions`] to an [`App`]; see [`App::tuner`].
#[derive(Debug, Clone)]
pub struct Tuner {
    tx: UnboundedSender<LiveOptions>,
}

impl Tuner {
    /// Apply `options`; ignored once the application is gone.
    pub fn set(&self, options: LiveOptions) {
        let _ = self.tx.send(options);
    }
}

/// Owns the root component and drives the loop.
#[allow(clippy::struct_excessive_bools)]
pub struct App {
    suspend_tx: UnboundedSender<SuspendJob>,
    suspend_rx: UnboundedReceiver<SuspendJob>,
    tune_tx: UnboundedSender<LiveOptions>,
    tune_rx: UnboundedReceiver<LiveOptions>,
    root: Box<dyn Component>,
    render_interval: Duration,
    tx: UnboundedSender<Action>,
    rx: UnboundedReceiver<Action>,
    should_quit: bool,
    ignore_ctrl_c: bool,
    dirty: bool,
    mouse: bool,
}

impl App {
    /// Create an app around a root component. The first frame is always drawn.
    pub fn new(root: Box<dyn Component>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (suspend_tx, suspend_rx) = mpsc::unbounded_channel();
        let (tune_tx, tune_rx) = mpsc::unbounded_channel();
        Self {
            suspend_tx,
            suspend_rx,
            root,
            render_interval: RENDER_INTERVAL,
            tx,
            rx,
            should_quit: false,
            ignore_ctrl_c: false,
            tune_tx,
            tune_rx,
            dirty: true,
            mouse: false,
        }
    }

    /// A handle for changing options while the application runs.
    pub fn tuner(&self) -> Tuner {
        Tuner {
            tx: self.tune_tx.clone(),
        }
    }

    /// Take over changed options; `true` when the mouse capture must change.
    fn tune(&mut self, options: LiveOptions) -> bool {
        self.render_interval = frame_interval(options.fps);
        self.ignore_ctrl_c = options.no_exit_on_ctrl_c;
        std::mem::replace(&mut self.mouse, options.mouse) != options.mouse
    }

    /// Deliver mouse events to the root component (the terminal must also have
    /// mouse capture on: see [`crate::terminal::init_with`]).
    pub fn with_mouse(mut self, on: bool) -> Self {
        self.mouse = on;
        self
    }

    /// Bracketed paste goes to [`Component::handle_paste`] only, never through
    /// the keymap, so pasted text cannot trigger action keys.
    pub fn paste(&mut self, text: &str) {
        self.dirty = true;
        let follow_ups = self.root.handle_paste(text);
        self.queue(follow_ups);
    }

    /// Deliver a mouse event (ignored unless enabled with [`App::with_mouse`]).
    pub fn mouse(&mut self, event: &crate::input::MouseInput) {
        if self.mouse {
            self.dirty = true;
            let follow_ups = self.root.handle_mouse(event);
            self.queue(follow_ups);
        }
    }

    fn queue(&mut self, follow_ups: Vec<Action>) {
        for follow_up in follow_ups {
            if follow_up == Action::Render {
                self.dirty = true;
            } else {
                // The receiver lives in `self`, so this cannot fail.
                let _ = self.tx.send(follow_up);
            }
        }
    }

    /// Keep running on Ctrl-C (`k9s.noExitOnCtrlC`); `:q` still quits.
    #[must_use]
    pub fn with_no_exit_on_ctrl_c(mut self, on: bool) -> Self {
        self.ignore_ctrl_c = on;
        self
    }

    /// The action of a terminal event, unless it is a Ctrl-C that is ignored.
    fn event_action(&self, ev: &Event) -> Option<Action> {
        let action = map_event(ev)?;
        let ctrl_c = action == Action::Quit && matches!(ev, Event::Key(_));
        (!(ctrl_c && self.ignore_ctrl_c)).then_some(action)
    }

    /// Cap redraws at `fps` per second (`k9rs.fps`; clamped to 1..=120).
    #[must_use]
    pub fn with_fps(mut self, fps: u16) -> Self {
        self.render_interval = frame_interval(fps);
        self
    }

    /// A handle for running terminal-owning child processes (see [`Suspender`]).
    pub fn suspender(&self) -> Suspender {
        Suspender {
            tx: self.suspend_tx.clone(),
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
            _ => self.dirty |= self.root.redraws(action),
        }
        let follow_ups = self.root.handle_action(action);
        self.queue(follow_ups);
    }

    /// Draw if dirty.
    pub fn render<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> Result<(), B::Error> {
        if self.dirty {
            terminal.draw(|f| self.root.draw(f, f.area()))?;
            self.dirty = false;
        }
        Ok(())
    }

    /// Forget what is on screen after someone else wrote to it, adapting to a
    /// resize that happened meanwhile.
    ///
    /// Deliberately not `Terminal::clear`: that asks the terminal for the cursor
    /// position, and a lost reply would end the application.
    fn redraw_from_scratch<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> Result<(), B::Error> {
        // Best effort: resizing also queries the cursor; `draw` retries it.
        let _ = terminal.autoresize();
        terminal.backend_mut().clear()?;
        // Blank the "previous frame" so the next draw writes every cell.
        terminal.swap_buffers();
        self.dirty = true;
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
        let mut render = interval(self.render_interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        render.set_missed_tick_behavior(MissedTickBehavior::Skip);

        while !self.should_quit {
            tokio::select! {
                ev = events.next() => match ev {
                    Some(Ok(Event::Paste(text))) => self.paste(&text),
                    Some(Ok(Event::Mouse(m))) => if let Some(m) = map_mouse(m) { self.mouse(&m); },
                    Some(Ok(ev)) => if let Some(a) = self.event_action(&ev) { self.update(&a); },
                    Some(Err(e)) => return Err(e),
                    None => break,
                },
                Some(a) = self.rx.recv() => self.update(&a),
                Some(job) = self.suspend_rx.recv() => {
                    // Stop reading the terminal before the child needs it.
                    drop(events);
                    let _ = crate::terminal::restore();
                    // A panic in the job must not take the loop down.
                    let _ = tokio::task::spawn_blocking(job).await;
                    crate::terminal::enter(self.mouse)?;
                    self.redraw_from_scratch(terminal)?;
                    // Only now: anything above that queries the terminal must
                    // not compete with a reader for the reply.
                    events = EventStream::new();
                    self.dirty = true;
                }
                Some(options) = self.tune_rx.recv() => {
                    let old = self.render_interval;
                    if self.tune(options) {
                        crate::terminal::set_mouse(options.mouse)?;
                    }
                    if self.render_interval != old {
                        render = interval(self.render_interval);
                        render.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    }
                }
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
    fn ctrl_c_can_be_ignored() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let app = App::new(Box::new(Home::default()));
        assert_eq!(app.event_action(&ctrl_c), Some(Action::Quit));
        let app = app.with_no_exit_on_ctrl_c(true);
        assert_eq!(app.event_action(&ctrl_c), None);
    }

    #[test]
    fn options_can_change_while_running() {
        let mut app = App::new(Box::new(Home::default()));
        let mut options = LiveOptions {
            fps: 10,
            mouse: true,
            no_exit_on_ctrl_c: true,
        };
        app.tuner().set(options);
        let queued = app.tune_rx.try_recv().unwrap();
        assert!(app.tune(queued), "the mouse capture changes");
        assert_eq!(app.render_interval, Duration::from_millis(100));
        assert!(app.ignore_ctrl_c && app.mouse);
        options.fps = 20;
        assert!(!app.tune(options));
    }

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
    fn redraw_from_scratch_repaints_every_cell() {
        use ratatui::backend::Backend as _;
        let mut app = App::new(Box::new(Home::new()));
        let mut term = Terminal::new(TestBackend::new(40, 6)).unwrap();
        app.render(&mut term).unwrap();
        let before = term.backend().buffer().clone();
        // A child process wrote over the screen.
        term.backend_mut().clear().unwrap();
        app.redraw_from_scratch(&mut term).unwrap();
        app.render(&mut term).unwrap();
        assert_eq!(term.backend().buffer(), &before);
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

    #[test]
    fn the_fps_setting_sets_the_frame_interval() {
        assert_eq!(frame_interval(10), Duration::from_millis(100));
        assert_eq!(frame_interval(0), Duration::from_secs(1));
        assert_eq!(frame_interval(u16::MAX), frame_interval(120));
    }
}
