//! The terminal window title: `k9rs: <context>/<namespace>`, restored on exit
//! (k9s #1037).
//!
//! Restoring uses the xterm title stack (`CSI 22;0 t` push, `CSI 23;0 t` pop),
//! which terminals that cannot read their own title still implement.

use std::io::Write;

/// Escape sequence that saves the current title.
pub const PUSH: &str = "\x1b[22;0t";
/// Escape sequence that restores the saved title.
pub const POP: &str = "\x1b[23;0t";

/// The OSC 0 sequence that sets icon name and window title. Control characters
/// in the text are dropped so a hostile context name cannot inject sequences.
pub fn set_sequence(context: &str, namespace: &str) -> String {
    let raw = if namespace.is_empty() {
        format!("k9rs: {context}")
    } else {
        format!("k9rs: {context}/{namespace}")
    };
    let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
    format!("\x1b]0;{clean}\x07")
}

/// Writes title sequences to a terminal (or any writer, in tests).
pub struct TerminalTitle {
    out: Box<dyn Write + Send>,
    last: Option<(String, String)>,
    pushed: bool,
}

impl TerminalTitle {
    /// A title writer over `out`.
    pub fn new(out: Box<dyn Write + Send>) -> Self {
        Self {
            out,
            last: None,
            pushed: false,
        }
    }

    fn emit(&mut self, s: &str) {
        // A terminal that went away is the event loop's problem, not ours.
        let _ = self.out.write_all(s.as_bytes());
        let _ = self.out.flush();
    }

    /// Set the title; a no-op if it did not change. Saves the original title
    /// first, once.
    pub fn set(&mut self, context: &str, namespace: &str) {
        if context.is_empty() {
            return;
        }
        let now = (context.to_owned(), namespace.to_owned());
        if self.last.as_ref() == Some(&now) {
            return;
        }
        if !self.pushed {
            self.pushed = true;
            self.emit(PUSH);
        }
        self.emit(&set_sequence(context, namespace));
        self.last = Some(now);
    }

    /// Write the current title again.
    pub fn reapply(&mut self) {
        if let Some((context, namespace)) = self.last.clone() {
            self.emit(&set_sequence(&context, &namespace));
        }
    }

    /// Restore the title that was there before [`TerminalTitle::set`].
    pub fn restore(&mut self) {
        if std::mem::take(&mut self.pushed) {
            self.emit(POP);
        }
        self.last = None;
    }
}

impl Drop for TerminalTitle {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sink;

    #[test]
    fn sets_once_per_change_and_restores_on_drop() {
        let sink = Sink::default();
        {
            let mut t = TerminalTitle::new(Box::new(sink.clone()));
            t.set("prod", "kube-system");
            t.set("prod", "kube-system");
            t.set("prod", "all");
            assert_eq!(
                sink.text(),
                format!("{PUSH}\x1b]0;k9rs: prod/kube-system\x07\x1b]0;k9rs: prod/all\x07")
            );
        }
        assert!(sink.text().ends_with(POP));
        assert_eq!(sink.text().matches(PUSH).count(), 1);
    }

    #[test]
    fn nothing_is_written_when_never_set() {
        let sink = Sink::default();
        drop(TerminalTitle::new(Box::new(sink.clone())));
        assert_eq!(sink.text(), "");
    }

    #[test]
    fn control_characters_are_stripped() {
        assert_eq!(
            set_sequence("a\x1b]0;evil\x07", "ns"),
            "\x1b]0;k9rs: a]0;evil/ns\x07"
        );
    }
}
