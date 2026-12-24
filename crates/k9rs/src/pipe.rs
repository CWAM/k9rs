//! Piping the log view's text into a command (k9s #785).
//!
//! The command line is split into arguments like a shell would, but **no shell
//! runs** unless the user ticks `sh -c`. Output is captured into a text view;
//! "interactive" hands the terminal to the command instead (`less`, `fzf`).

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use k9rs_core::{Key, KeyCode};
use k9rs_plugin::split_words;
use k9rs_tui::{Dialog, DialogEvent, DialogValue, FieldKind, FieldSpec, InputDialog, Theme};
use ratatui::Frame;
use ratatui::layout::Rect;

/// Captured commands are killed after this long.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Captured output beyond this many bytes (per stream) is discarded.
pub const MAX_OUTPUT: usize = 4 * 1024 * 1024;
/// Commands remembered for `↑`.
pub const HISTORY: usize = 50;

const COMMAND: &str = "command";
const SHELL: &str = "shell";
const INTERACTIVE: &str = "interactive";

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeRequest {
    /// The command line as typed.
    pub command: String,
    /// Run it with `sh -c`.
    pub shell: bool,
    /// Give it the terminal.
    pub interactive: bool,
}

impl PipeRequest {
    /// Read the answer of a [`PipeDialog`]; `None` for a cancelled or empty one.
    pub fn from_value(value: Option<&DialogValue>) -> Option<Self> {
        let value = value?;
        let command = value.field(COMMAND)?.trim().to_owned();
        (!command.is_empty()).then(|| Self {
            command,
            shell: value.field(SHELL) == Some("true"),
            interactive: value.field(INTERACTIVE) == Some("true"),
        })
    }

    /// The program and its arguments.
    ///
    /// # Errors
    /// Unbalanced quotes, or nothing to run.
    pub fn argv(&self) -> Result<Vec<String>, String> {
        if self.shell {
            return Ok(vec!["sh".into(), "-c".into(), self.command.clone()]);
        }
        let argv = split_words(&self.command)
            .ok_or_else(|| format!("cannot parse {:?}: unbalanced quotes", self.command))?;
        if argv.is_empty() {
            return Err("nothing to run".into());
        }
        Ok(argv)
    }
}

/// The command prompt; `↑` / `↓` in the command field walk the history.
#[derive(Debug)]
pub struct PipeDialog {
    inner: InputDialog,
    history: Vec<String>,
    /// Index into `history` while browsing it.
    at: Option<usize>,
    theme: Theme,
}

/// Add `command` as the newest of at most [`HISTORY`] commands.
pub fn remember(history: &mut Vec<String>, command: &str) {
    history.retain(|c| c != command);
    history.push(command.to_owned());
    let excess = history.len().saturating_sub(HISTORY);
    history.drain(..excess);
}

fn form(command: &str, shell: &str, interactive: &str) -> InputDialog {
    InputDialog::new(
        "Pipe log lines to command",
        vec![
            FieldSpec::new(COMMAND, "command", FieldKind::Text)
                .default_value(command)
                .required(),
            FieldSpec::new(SHELL, "run with sh -c", FieldKind::Bool).default_value(shell),
            FieldSpec::new(INTERACTIVE, "interactive (less, …)", FieldKind::Bool)
                .default_value(interactive),
        ],
    )
    .with_lines(vec!["↑ recalls earlier commands".into()])
}

impl PipeDialog {
    /// A prompt offering `history` (oldest first).
    pub fn new(history: Vec<String>) -> Self {
        Self {
            inner: form("", "false", "false"),
            history,
            at: None,
            theme: Theme::default(),
        }
    }

    fn recall(&mut self, at: Option<usize>) {
        let value = |name| self.inner.value(name).unwrap_or("false").to_owned();
        let command = at.map_or("", |i| self.history[i].as_str());
        self.inner =
            form(command, &value(SHELL), &value(INTERACTIVE)).with_theme(self.theme.clone());
        self.at = at;
    }
}

impl Dialog for PipeDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        if self.inner.focus() == 0 {
            let older = match self.at {
                Some(i) => i.checked_sub(1).or(Some(0)),
                None => self.history.len().checked_sub(1),
            };
            match (key.code, self.at) {
                (KeyCode::Up, _) if older.is_some() => {
                    self.recall(older);
                    return DialogEvent::Pending;
                }
                (KeyCode::Down, Some(i)) => {
                    self.recall((i + 1 < self.history.len()).then_some(i + 1));
                    return DialogEvent::Pending;
                }
                // Enter on the command runs it; the checkboxes are optional.
                (KeyCode::Enter, _) => {
                    for _ in 0..2 {
                        self.inner.handle_key(&Key::new(KeyCode::Tab));
                    }
                }
                _ => {}
            }
        }
        self.inner.handle_key(key)
    }

    fn handle_paste(&mut self, text: &str) {
        self.inner.handle_paste(text);
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
        self.inner.set_theme(theme);
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.inner.draw(frame, area);
    }
}

fn spawn(argv: &[String], command: &mut Command) -> Result<Child, String> {
    let program = argv.first().ok_or("nothing to run")?;
    command
        .spawn()
        .map_err(|e| format!("cannot start `{program}`: {e}"))
}

/// Write `input` on a thread; a command may well stop reading early (`head`).
fn feed(child: &mut Child, input: String) {
    if let Some(mut stdin) = child.stdin.take() {
        thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
}

/// Keep the first [`MAX_OUTPUT`] bytes and drain the rest.
fn drain(stream: Option<impl Read + Send + 'static>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        if let Some(mut s) = stream {
            let limit = u64::try_from(MAX_OUTPUT).unwrap_or(u64::MAX);
            let _ = s.by_ref().take(limit).read_to_end(&mut kept);
            let _ = io::copy(&mut s, &mut io::sink());
        }
        String::from_utf8_lossy(&kept).into_owned()
    })
}

/// Kill the command and whatever it started (it has its own process group).
fn kill(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
}

/// Run `argv` with `input` on stdin and return what it printed. Blocks.
///
/// # Errors
/// The program cannot be started or takes longer than `timeout`.
pub fn run_captured(argv: &[String], input: String, timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(argv.first().ok_or("nothing to run")?);
    command
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = spawn(argv, &mut command)?;
    feed(&mut child, input);
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) if out.is_finished() && err.is_finished() => break status,
            Ok(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(_) => {
                kill(&mut child);
                let _ = child.wait();
                return Err(format!("killed after {}s", timeout.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let mut text = out.join().unwrap_or_default();
    text.push_str(&err.join().unwrap_or_default());
    if !status.success() {
        text.push_str(&format!("\n[{status}]\n"));
    } else if text.is_empty() {
        text.push_str("[no output]\n");
    }
    Ok(text)
}

/// Run `argv` on the real terminal with `input` on stdin. Blocks; the TUI must
/// be suspended.
///
/// # Errors
/// The program cannot be started or waited for.
pub fn run_interactive(argv: &[String], input: String) -> Result<(), String> {
    let mut command = Command::new(argv.first().ok_or("nothing to run")?);
    command.args(&argv[1..]).stdin(Stdio::piped());
    let mut child = spawn(argv, &mut command)?;
    feed(&mut child, input);
    child.wait().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(command: &str, shell: bool) -> PipeRequest {
        PipeRequest {
            command: command.into(),
            shell,
            interactive: false,
        }
    }

    #[test]
    fn arguments_are_split_without_a_shell() {
        assert_eq!(
            request("grep -e 'a b' $HOME; ls", false).argv().unwrap(),
            ["grep", "-e", "a b", "$HOME;", "ls"]
        );
        assert_eq!(
            request("a | b", true).argv().unwrap(),
            ["sh", "-c", "a | b"]
        );
        assert!(request("grep 'x", false).argv().is_err());
    }

    #[test]
    fn history_is_bounded_and_keeps_the_newest_once() {
        let mut h = Vec::new();
        for i in 0..HISTORY + 5 {
            remember(&mut h, &i.to_string());
        }
        remember(&mut h, "7");
        assert_eq!(h.len(), HISTORY);
        assert_eq!(h.last().map(String::as_str), Some("7"));
        assert_eq!(h.iter().filter(|c| *c == "7").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_interactive_command_reads_the_lines_and_reports_failure_to_start() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let argv = [
            "sh".to_owned(),
            "-c".to_owned(),
            format!("cat > '{}'", out.display()),
        ];
        run_interactive(&argv, "one\ntwo\n".into()).unwrap();
        assert_eq!(std::fs::read_to_string(out).unwrap(), "one\ntwo\n");
        assert!(run_interactive(&["/nonexistent/k9rs".to_owned()], String::new()).is_err());
        assert!(run_interactive(&[], String::new()).is_err());
    }

    #[test]
    fn up_recalls_history_and_enter_submits() {
        let mut d = PipeDialog::new(vec!["wc -l".into(), "grep x".into()]);
        let mut press = |code| d.handle_key(&Key::new(code));
        press(KeyCode::Up);
        press(KeyCode::Up);
        press(KeyCode::Down);
        let DialogEvent::Submit(v) = press(KeyCode::Enter) else {
            panic!("not submitted");
        };
        assert_eq!(
            PipeRequest::from_value(Some(&v)),
            Some(request("grep x", false))
        );
    }

    #[cfg(unix)]
    #[test]
    fn output_is_captured_and_runaways_are_killed() {
        let argv = |s: &str| request(s, true).argv().unwrap();
        let out = run_captured(&argv("grep b"), "abc\nxyz\n".into(), TIMEOUT).unwrap();
        assert_eq!(out, "abc\n");
        let out = run_captured(&argv("echo no >&2; exit 3"), String::new(), TIMEOUT).unwrap();
        assert!(out.starts_with("no\n") && out.contains('3'), "{out}");
        let err = run_captured(&argv("sleep 20"), String::new(), Duration::from_millis(100));
        assert!(err.unwrap_err().contains("killed"));
        assert!(run_captured(&["/nonexistent".into()], String::new(), TIMEOUT).is_err());
    }
}
