//! Terminal setup/restore. The panic hook restores the terminal *before* the
//! previous hook (e.g. color-eyre's report) prints, so the message is readable.

use std::io::{self, Stdout};

use crossterm::ExecutableCommand;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

/// The concrete terminal type used by the app.
pub type Tui = Terminal<CrosstermBackend<Stdout>>;

/// Install the panic hook. Call once, **after** installing any reporting hook
/// (color-eyre), and **before** [`init`].
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore();
        previous(info);
    }));
}

/// Enter raw mode and the alternate screen with bracketed paste on, mouse off.
pub fn init() -> io::Result<Tui> {
    init_with(false)
}

/// Like [`init`], optionally capturing the mouse (which disables native text
/// selection in most terminals, so it is opt-in).
pub fn init_with(mouse: bool) -> io::Result<Tui> {
    enter(mouse)?;
    Terminal::new(CrosstermBackend::new(io::stdout()))
}

/// Enter raw mode and the alternate screen (the terminal modes of [`init_with`]
/// without building a new `Terminal`). Used to resume after a suspend.
pub fn enter(mouse: bool) -> io::Result<()> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    out.execute(EnterAlternateScreen)?;
    out.execute(EnableBracketedPaste)?;
    if mouse {
        out.execute(EnableMouseCapture)?;
    }
    Ok(())
}

/// Start or stop capturing the mouse in an entered terminal.
pub fn set_mouse(on: bool) -> io::Result<()> {
    let mut out = io::stdout();
    if on {
        out.execute(EnableMouseCapture)?;
    } else {
        out.execute(DisableMouseCapture)?;
    }
    Ok(())
}

/// Leave the alternate screen and raw mode. Safe to call more than once.
pub fn restore() -> io::Result<()> {
    let mut out = io::stdout();
    // Best effort: these are harmless if they were never enabled.
    let _ = out.execute(DisableMouseCapture);
    let _ = out.execute(DisableBracketedPaste);
    let raw = disable_raw_mode();
    let screen = out.execute(LeaveAlternateScreen).map(|_| ());
    raw.and(screen)
}
