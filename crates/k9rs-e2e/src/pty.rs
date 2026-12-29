//! PTY-driven end-to-end helpers: run the real `k9rs` binary in a pseudo-terminal, feed it
//! keystrokes and inspect the rendered screen (parsed with `vt100`).
//!
//! Locating the binary: integration tests of this crate do not get
//! `CARGO_BIN_EXE_k9rs` (that only exists for the package that owns the binary), so
//! [`k9rs_binary`] looks for `<target>/<profile>/k9rs` next to the test executable and runs
//! `cargo build -p k9rs` once per test process if it is missing or older than one of the
//! sources Cargo recorded for it. Set `K9RS_BIN` to use a specific binary (no build), or
//! `K9RS_PTY_NO_BUILD=1` to skip the build step. When
//! no binary can be found the tests print `SKIP: …` and pass.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::{Duration, Instant};

use k9rs_fakeapi::{FakeApi, Options};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Terminal height.
pub const ROWS: u16 = 40;
/// Terminal width.
pub const COLS: u16 = 140;
/// Default wait for something to appear on screen; generous so loaded CI machines pass.
pub const WAIT: Duration = Duration::from_secs(30);

/// Path of the `k9rs` binary, building it if needed. `None` (after printing a `SKIP` note)
/// when it cannot be found.
pub fn k9rs_binary() -> Option<PathBuf> {
    static BUILD: Once = Once::new();
    if let Some(p) = std::env::var_os("K9RS_BIN").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    // <target>/<profile>/deps/<test-binary>
    let profile_dir = exe.parent()?.parent()?.to_path_buf();
    let bin = profile_dir.join(format!("k9rs{}", std::env::consts::EXE_SUFFIX));
    BUILD.call_once(|| {
        // `cargo build -p k9rs` resolves other features than `cargo test --workspace`
        // and would rebuild a binary the test run has only just built.
        if std::env::var_os("K9RS_PTY_NO_BUILD").is_some() || is_fresh(&bin) {
            return;
        }
        let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        cmd.args(["build", "-p", "k9rs", "--quiet"]);
        if profile_dir.file_name().is_some_and(|n| n == "release") {
            cmd.arg("--release");
        }
        match cmd.status() {
            Ok(s) if s.success() => {}
            Ok(s) => eprintln!("warning: `cargo build -p k9rs` failed ({s})"),
            Err(e) => eprintln!("warning: cannot run cargo to build k9rs: {e}"),
        }
    });
    if bin.is_file() {
        Some(bin)
    } else {
        eprintln!(
            "SKIP: k9rs binary not found at {} (run `cargo build -p k9rs` or set K9RS_BIN)",
            bin.display()
        );
        None
    }
}

/// Is `bin` newer than every file in Cargo's dep-info (`k9rs.d`) and the lock file?
/// `false` whenever that cannot be told.
fn is_fresh(bin: &Path) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(built) = modified(bin) else {
        return false;
    };
    let Ok(dep_info) = std::fs::read_to_string(bin.with_extension("d")) else {
        return false;
    };
    let Some((_, sources)) = dep_info.split_once(": ") else {
        return false;
    };
    // Spaces within a path are escaped with a backslash.
    let sources = sources.trim_end().replace("\\ ", "\0");
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    sources
        .split(' ')
        .map(|s| PathBuf::from(s.replace('\0', " ")))
        .chain([lock])
        .all(|source| modified(&source).is_some_and(|at| at <= built))
}

/// Distinct lines kept in the recent-messages history.
const HISTORY_CAP: usize = 50;
/// Bottom rows (status/flash line, prompt) whose changes are always recorded.
const BOTTOM_ROWS: usize = 3;
/// Words (lower case) that make any changed row worth recording, wherever it is.
const NOTABLE: &[&str] = &[
    "error",
    "cannot",
    "not ",
    "unknown",
    "failed",
    "connecting",
    "invalid",
    "denied",
    "timed out",
    "warn",
];

/// Recent messages: rows of the screen that changed and were either at the bottom or
/// mention something notable. Flashes vanish after a few seconds; this keeps them.
#[derive(Default)]
struct History {
    /// Time since the Term started, and the text; oldest first, distinct texts only.
    lines: VecDeque<(Duration, String)>,
    /// The screen rows as of the previous observation.
    prev: Vec<String>,
}

impl History {
    /// Compare `screen` with the previous observation and record what changed.
    fn observe(&mut self, screen: &vt100::Screen, at: Duration) {
        let rows: Vec<String> = screen
            .rows(0, screen.size().1.get())
            .map(|r| r.trim_end().to_owned())
            .collect();
        let total = rows.len();
        for (i, text) in rows.iter().enumerate() {
            if self.prev.get(i) == Some(text) || text.trim().is_empty() {
                continue;
            }
            let bottom = total - i <= BOTTOM_ROWS;
            let lower = text.to_lowercase();
            if bottom || NOTABLE.iter().any(|w| lower.contains(w)) {
                self.push(at, text.trim().to_owned());
            }
        }
        self.prev = rows;
    }

    /// Record `text` at `at`. A text already in the history moves to the newest end.
    fn push(&mut self, at: Duration, text: String) {
        self.lines.retain(|(_, t)| *t != text);
        self.lines.push_back((at, text));
        while self.lines.len() > HISTORY_CAP {
            self.lines.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_records_changed_bottom_and_notable_rows_once_and_is_capped() {
        let mut parser = vt100::Parser::new(
            std::num::NonZeroU16::new(10).expect("rows"),
            std::num::NonZeroU16::new(60).expect("cols"),
            0,
        );
        let mut h = History::default();
        // Plain table row in the middle: not recorded. Bottom row: recorded.
        parser.process(b"\x1b[3;1Hdata row\x1b[10;1Hstatus here");
        h.observe(parser.screen(), Duration::from_secs(1));
        // Same screen again: nothing new.
        h.observe(parser.screen(), Duration::from_secs(2));
        // A notable row higher up is recorded too.
        parser.process(b"\x1b[5;1HError: boom");
        h.observe(parser.screen(), Duration::from_secs(3));
        let texts: Vec<&str> = h.lines.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts, ["status here", "Error: boom"]);

        // Re-showing a text moves it to the newest end without duplicating it.
        h.push(Duration::from_secs(4), "status here".into());
        let texts: Vec<&str> = h.lines.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts, ["Error: boom", "status here"]);

        for i in 0..HISTORY_CAP + 10 {
            h.push(Duration::from_secs(5), format!("line {i}"));
        }
        assert_eq!(h.lines.len(), HISTORY_CAP);
        assert_eq!(h.lines.front().map(|(_, t)| t.as_str()), Some("line 10"));
    }
}

/// A running `k9rs` in a pseudo-terminal.
pub struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    parser: Arc<Mutex<vt100::Parser>>,
    eof: Arc<AtomicBool>,
    raw: Arc<Mutex<Vec<u8>>>,
    history: Arc<Mutex<History>>,
    _home: tempfile::TempDir,
}

impl std::fmt::Debug for Term {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Term").finish_non_exhaustive()
    }
}

impl Term {
    /// Spawn `bin` with `--kubeconfig <kubeconfig> --no-import` plus `args`. Config, state,
    /// cache and `HOME` are redirected into a temporary directory.
    ///
    /// # Panics
    /// Panics if the PTY cannot be created or the binary cannot be started.
    pub fn spawn(bin: &Path, kubeconfig: &Path, args: &[&str]) -> Self {
        Self::spawn_with(bin, kubeconfig, args, |_| Vec::new())
    }

    /// [`Self::spawn`], with `setup` run on the temporary `HOME` first (write
    /// config files under `config/k9rs/`); it returns extra environment variables.
    ///
    /// # Panics
    /// Like [`Self::spawn`].
    pub fn spawn_with(
        bin: &Path,
        kubeconfig: &Path,
        args: &[&str],
        setup: impl FnOnce(&Path) -> Vec<(String, String)>,
    ) -> Self {
        let mut all = vec![std::ffi::OsStr::new("--kubeconfig"), kubeconfig.as_os_str()];
        all.push(std::ffi::OsStr::new("--no-import"));
        all.extend(args.iter().map(std::ffi::OsStr::new));
        Self::spawn_bare(bin, &all, setup)
    }

    /// [`Self::spawn_with`] with exactly `args`: no `--kubeconfig`, no
    /// `--no-import`, so that start-up finds things by itself.
    ///
    /// # Panics
    /// Like [`Self::spawn`].
    pub fn spawn_bare(
        bin: &Path,
        args: &[impl AsRef<std::ffi::OsStr>],
        setup: impl FnOnce(&Path) -> Vec<(String, String)>,
    ) -> Self {
        let home = short_tempdir();
        let extra_env = setup(home.path());
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut cmd = CommandBuilder::new(bin);
        cmd.args(args);
        cmd.env_clear();
        for k in ["PATH", "LANG", "LC_ALL"] {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("HOME", home.path());
        cmd.env("XDG_CONFIG_HOME", home.path().join("config"));
        cmd.env("XDG_STATE_HOME", home.path().join("state"));
        cmd.env("XDG_CACHE_HOME", home.path().join("cache"));
        cmd.env("XDG_DATA_HOME", home.path().join("data"));
        cmd.env("NO_PROXY", "127.0.0.1,localhost,::1");
        cmd.env("NO_COLOR", "");
        cmd.env_remove("NO_COLOR");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let child = pair.slave.spawn_command(cmd).expect("spawn k9rs");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("pty reader");
        let writer = pair.master.take_writer().expect("pty writer");
        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            std::num::NonZeroU16::new(ROWS).expect("rows"),
            std::num::NonZeroU16::new(COLS).expect("cols"),
            0,
        )));
        let eof = Arc::new(AtomicBool::new(false));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let history = Arc::new(Mutex::new(History::default()));
        let started = Instant::now();
        {
            let (parser, eof, raw, history) =
                (parser.clone(), eof.clone(), raw.clone(), history.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    raw.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .extend_from_slice(&buf[..n]);
                    let mut p = parser.lock().unwrap_or_else(PoisonError::into_inner);
                    p.process(&buf[..n]);
                    history
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .observe(p.screen(), started.elapsed());
                }
                eof.store(true, Ordering::SeqCst);
            });
        }
        Self {
            master: pair.master,
            writer,
            child,
            parser,
            eof,
            raw,
            history,
            _home: home,
        }
    }

    /// The visible screen as plain text (trailing blanks trimmed, rows joined by `\n`).
    pub fn screen(&self) -> String {
        let p = self.parser.lock().unwrap_or_else(PoisonError::into_inner);
        p.screen()
            .rows(0, p.screen().size().1.get())
            .map(|r| r.trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Recent messages: rows that changed on the screen (the bottom rows, or any row
    /// with a word such as "error" or "unknown"), oldest first, each with the time since
    /// the terminal started. Distinct texts only, at most the last 50. Survives after
    /// the message has left the screen.
    pub fn recent_lines(&self) -> Vec<(Duration, String)> {
        self.history
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lines
            .iter()
            .cloned()
            .collect()
    }

    /// Everything the program wrote so far, escape sequences included.
    pub fn output(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap_or_else(PoisonError::into_inner))
            .into_owned()
    }

    /// How many times the program has entered the alternate screen: once at
    /// start and once more each time it resumes after handing the terminal to
    /// another program. Counted in the raw output, so unlike
    /// [`Self::in_alt_screen`] it cannot miss a quick leave-and-return.
    pub fn alt_screen_entries(&self) -> usize {
        self.output().matches("\x1b[?1049h").count()
    }

    /// Process id of the running program.
    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// The visible screen including colour and attribute escapes: changes when
    /// only a highlight (such as the cursor line) moves.
    pub fn screen_formatted(&self) -> String {
        self.parser
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .screen()
            .contents_formatted()
    }

    /// Frames drawn so far: the TUI hides the cursor once per draw.
    pub fn frames(&self) -> usize {
        self.raw
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .windows(6)
            .filter(|w| *w == b"\x1b[?25l")
            .count()
    }

    /// The background colour of the cell at (`row`, `col`).
    pub fn background(&self, row: u16, col: u16) -> Option<vt100::Color> {
        self.parser
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .screen()
            .cell(row, col)
            .map(vt100::Cell::bgcolor)
    }

    /// `true` while the terminal is in the alternate screen buffer.
    pub fn in_alt_screen(&self) -> bool {
        self.parser
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .screen()
            .alternate_screen()
    }

    /// `true` if the application has hidden the cursor.
    pub fn cursor_hidden(&self) -> bool {
        self.parser
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .screen()
            .hide_cursor()
    }

    /// Type `text` verbatim (use `\r` for Enter, `\x1b` for Esc).
    ///
    /// # Panics
    /// Panics if the write to the PTY fails while the process is still alive.
    pub fn send(&mut self, text: &str) {
        if let Err(e) = self
            .writer
            .write_all(text.as_bytes())
            .and_then(|()| self.writer.flush())
            && !self.eof.load(Ordering::SeqCst)
        {
            panic!("write to pty failed: {e}");
        }
    }

    /// Poll until `pred` holds for the screen, or `timeout` passes. `Err` carries the last screen.
    pub fn wait_until(
        &self,
        timeout: Duration,
        pred: impl Fn(&str) -> bool,
    ) -> Result<String, String> {
        let end = Instant::now() + timeout;
        loop {
            let s = self.screen();
            if pred(&s) {
                return Ok(s);
            }
            if Instant::now() >= end {
                return Err(s);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Like [`fail`], and also lists [`Self::recent_lines`] after the screen.
    fn fail_waiting(&self, msg: &str, screen: &str) -> ! {
        let mut recent = String::from("\nrecent messages (seconds since start):");
        let lines = self.recent_lines();
        if lines.is_empty() {
            recent.push_str("\n  (none)");
        }
        for (at, text) in lines {
            let _ = write!(recent, "\n  {:>7.2}s  {text}", at.as_secs_f64());
        }
        fail_with(msg, screen, &recent)
    }

    /// Wait until `needle` is on screen; `Err` carries the final screen dump.
    pub fn wait_for_text(&self, needle: &str, timeout: Duration) -> Result<String, String> {
        self.wait_until(timeout, |s| s.contains(needle))
    }

    /// [`Self::wait_for_text`] with [`WAIT`] that panics with a screen dump on failure.
    ///
    /// # Panics
    /// Panics (with the screen contents) if `needle` does not appear.
    pub fn expect(&self, needle: &str) -> String {
        self.wait_for_text(needle, WAIT)
            .unwrap_or_else(|s| self.fail_waiting(&format!("timed out waiting for {needle:?}"), &s))
    }

    /// Wait until `needle` is no longer on screen.
    ///
    /// # Panics
    /// Panics (with the screen contents) if `needle` stays visible.
    pub fn expect_gone(&self, needle: &str) -> String {
        self.wait_until(WAIT, |s| !s.contains(needle))
            .unwrap_or_else(|s| self.fail_waiting(&format!("{needle:?} never disappeared"), &s))
    }

    /// Wait for the process to exit; returns its exit code.
    pub fn wait_exit(&mut self, timeout: Duration) -> Option<u32> {
        let end = Instant::now() + timeout;
        loop {
            if let Ok(Some(st)) = self.child.try_wait() {
                // Let the reader drain the last bytes (the alt-screen restore sequence).
                std::thread::sleep(Duration::from_millis(100));
                return Some(st.exit_code());
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Resize the terminal.
    pub fn resize(&self, rows: u16, cols: u16) {
        if let (Some(r), Some(c)) = (
            std::num::NonZeroU16::new(rows),
            std::num::NonZeroU16::new(cols),
        ) {
            self.parser
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .screen_mut()
                .set_size(r, c);
        }
        let _ = self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// Panic with `msg` and a framed dump of `screen`.
///
/// # Panics
/// Always.
pub fn fail(msg: &str, screen: &str) -> ! {
    fail_with(msg, screen, "")
}

/// [`fail`] with `after` appended below the frame.
fn fail_with(msg: &str, screen: &str, after: &str) -> ! {
    let bar = "─".repeat(60);
    panic!(
        "{msg}\n┌{bar}\n{}\n└{bar}{after}",
        screen.replace('\n', "\n│")
    );
}

/// A fake API server plus a `k9rs` running against it.
#[derive(Debug)]
pub struct Session {
    /// The fake server (mutate `api.store()` to change the "cluster").
    pub api: FakeApi,
    /// The terminal running k9rs.
    pub term: Term,
    dir: tempfile::TempDir,
}

impl Session {
    /// The kubeconfig k9rs was started with.
    pub fn kubeconfig(&self) -> PathBuf {
        self.dir.path().join("kubeconfig")
    }

    /// Start the fake API with `opts` and k9rs with `args`. `None` if the binary is missing.
    ///
    /// # Panics
    /// Panics when the fake server cannot start.
    pub fn start(opts: Options, args: &[&str]) -> Option<Self> {
        Self::start_with(opts, args, |_| Vec::new())
    }

    /// [`Self::start`] with a `setup` step, see [`Term::spawn_with`].
    ///
    /// # Panics
    /// Panics when the fake server cannot start.
    pub fn start_with(
        opts: Options,
        args: &[&str],
        setup: impl FnOnce(&Path) -> Vec<(String, String)>,
    ) -> Option<Self> {
        let bin = k9rs_binary()?;
        let api = FakeApi::start_blocking(opts).expect("start fake API");
        let dir = short_tempdir();
        let kc = dir.path().join("kubeconfig");
        api.write_kubeconfig(&kc).expect("write kubeconfig");
        let term = Term::spawn_with(&bin, &kc, args, setup);
        Some(Self { api, term, dir })
    }

    /// [`Self::start`] with default fixtures, waiting for the pods table to appear.
    pub fn start_ready() -> Option<Self> {
        let s = Self::start(Options::default(), &[])?;
        s.term.expect("crashloop");
        Some(s)
    }
}

/// A temporary directory with a short path. Its paths reach the screen (the
/// kubeconfig in a kubectl command line, the file a dump was saved to), and the
/// per-user temp folder on macOS (`/var/folders/…/T/`) is long enough to wrap or
/// cut them off at the terminal's width.
fn short_tempdir() -> tempfile::TempDir {
    #[cfg(unix)]
    let dir = tempfile::Builder::new().prefix("k9rs-").tempdir_in("/tmp");
    #[cfg(not(unix))]
    let dir = tempfile::tempdir();
    dir.expect("tempdir")
}
