//! Helpers used by more than one PTY test module.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::Options;

/// Start k9rs on the fake cluster `opts` with `files` (paths relative to its
/// config dir) and wait for the pods.
pub fn start(opts: Options, files: &[(&str, &str)], args: &[&str]) -> Option<Session> {
    let s = Session::start_with(opts, args, |home| {
        for (rel, text) in files {
            write_config(home, rel, text);
        }
        Vec::new()
    })?;
    s.term.expect("crashloop");
    Some(s)
}

/// Poll until `done` holds, failing after [`WAIT`].
pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait for a table row where the word `name` is directly followed by `next`
/// (the kind column of a mixed view). A frame title shows before the rows of a
/// slow view do, and a key pressed then has nothing to act on.
pub fn wait_for_row(s: &Session, name: &str, next: &str) {
    s.term
        .wait_until(WAIT, |screen| {
            screen.lines().any(|l| {
                let mut words = l.split_whitespace();
                words.any(|w| w.trim_start_matches('│') == name) && words.next() == Some(next)
            })
        })
        .unwrap_or_else(|t| panic!("no row {name} {next} in\n{t}"));
}

/// The local end of a forward to port 80 named on screen.
pub fn local_port(screen: &str) -> Option<u16> {
    screen
        .split_whitespace()
        .find_map(|w| w.strip_suffix(":80")?.parse().ok())
}

/// Write `text` to `rel` under the k9rs config dir of the temporary home.
pub fn write_config(home: &Path, rel: &str, text: &str) {
    let path = home.join("config/k9rs").join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write config");
}

/// A shell script in `home` to use as `$EDITOR`.
pub fn editor(home: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = home.join("editor.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).expect("script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}
