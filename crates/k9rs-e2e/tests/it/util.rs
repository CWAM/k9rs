//! Helpers used by more than one PTY test module.
#![cfg(unix)]

use std::path::Path;
use std::time::{Duration, Instant};

use k9rs_e2e::pty::WAIT;

/// Poll until `done` holds, failing after [`WAIT`].
pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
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
