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

/// The exit status of a Rust program that panicked.
const PANIC_STATUS: i32 = 101;

/// The concrete terminal type used by the app.
pub type Tui = Terminal<CrosstermBackend<Stdout>>;

/// Install the panic hook. Call once, **after** installing any reporting hook
/// (color-eyre), and **before** [`init`].
///
/// A panic on any thread ends the process. The terminal is restored by then, so
/// a program that kept running (tokio contains a task's panic) would draw over
/// the shell's screen, with some part of it dead.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore();
        previous(info);
        // The main thread unwinds out of the program by itself.
        if std::thread::current().name() != Some("main") {
            std::process::exit(PANIC_STATUS);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_on_another_thread_ends_the_process() {
        // The hook is for a whole process, so this test runs itself in one.
        const CHILD: &str = "K9RS_TEST_PANIC_CHILD";
        if std::env::var_os(CHILD).is_some() {
            install_panic_hook();
            let _ = std::thread::spawn(|| panic!("in a thread")).join();
            // Reached only if the process survived.
            std::process::exit(0);
        }
        let name = "terminal::tests::a_panic_on_another_thread_ends_the_process";
        let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .expect("run the child");
        assert_eq!(child.status.code(), Some(PANIC_STATUS));
    }
}
