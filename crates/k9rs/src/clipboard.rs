//! Copy text to the clipboard.
//!
//! Locally the system clipboard is used ([`arboard`]); over SSH (`SSH_TTY` or
//! `SSH_CONNECTION` set) — and whenever the system clipboard is unavailable —
//! the text is sent to the *terminal* with the OSC 52 escape sequence, which
//! most modern terminals turn into a copy on the user's own machine.

use std::io::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Largest payload (bytes of text) sent through OSC 52; many terminals drop more.
pub const OSC52_MAX: usize = 74_994;

/// How a copy was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// The system clipboard.
    System,
    /// An OSC 52 escape sequence written to the terminal.
    Osc52,
}

/// Something that can copy text.
pub trait Clipboard: Send {
    /// Copy `text`; the error is fit for the status line.
    fn copy(&mut self, text: &str) -> Result<Method, String>;
}

/// The OSC 52 "set clipboard" sequence for `text`.
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

/// Is this session remote (so the local clipboard is the wrong one)?
pub fn is_remote(get: impl Fn(&str) -> Option<String>) -> bool {
    ["SSH_TTY", "SSH_CONNECTION"]
        .iter()
        .any(|k| get(k).is_some_and(|v| !v.is_empty()))
}

/// System clipboard with an OSC 52 fallback.
pub struct SystemClipboard {
    out: Box<dyn Write + Send>,
    remote: bool,
    // Kept alive: on X11 the clipboard owner must outlive the copy.
    system: Option<arboard::Clipboard>,
}

impl SystemClipboard {
    /// A clipboard writing OSC 52 to `out`; `remote` skips the system clipboard.
    pub fn new(out: Box<dyn Write + Send>, remote: bool) -> Self {
        Self {
            out,
            remote,
            system: None,
        }
    }

    /// Detect SSH from the process environment.
    pub fn from_env(out: Box<dyn Write + Send>) -> Self {
        Self::new(out, is_remote(|k| std::env::var(k).ok()))
    }

    fn try_system(&mut self, text: &str) -> bool {
        if self.system.is_none() {
            self.system = arboard::Clipboard::new().ok();
        }
        self.system
            .as_mut()
            .is_some_and(|c| c.set_text(text.to_owned()).is_ok())
    }
}

impl Clipboard for SystemClipboard {
    fn copy(&mut self, text: &str) -> Result<Method, String> {
        if !self.remote && self.try_system(text) {
            return Ok(Method::System);
        }
        if text.len() > OSC52_MAX {
            return Err(format!(
                "{} bytes is too much for the terminal clipboard (limit {OSC52_MAX})",
                text.len()
            ));
        }
        self.out
            .write_all(osc52(text).as_bytes())
            .and_then(|()| self.out.flush())
            .map_err(|e| format!("cannot write to the terminal: {e}"))?;
        Ok(Method::Osc52)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sink;

    #[test]
    fn osc52_is_base64_in_an_escape() {
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn ssh_detection() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert!(is_remote(env(&[("SSH_TTY", "/dev/pts/3")])));
        assert!(is_remote(env(&[(
            "SSH_CONNECTION",
            "1.2.3.4 1 5.6.7.8 22"
        )])));
        assert!(!is_remote(env(&[("SSH_TTY", "")])));
        assert!(!is_remote(env(&[])));
    }

    #[test]
    fn remote_sessions_use_osc52_only() {
        let sink = Sink::default();
        let mut c = SystemClipboard::new(Box::new(sink.clone()), true);
        assert_eq!(c.copy("web-1"), Ok(Method::Osc52));
        assert_eq!(sink.text(), osc52("web-1"));
    }

    #[test]
    fn oversized_osc52_is_refused() {
        let mut c = SystemClipboard::new(Box::new(Sink::default()), true);
        assert!(c.copy(&"x".repeat(OSC52_MAX + 1)).is_err());
    }
}
