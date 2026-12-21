//! The terminal window title: `k9rs: <context>/<namespace>`, restored on exit
//! (k9s #1037).
//!
//! Restoring uses the xterm title stack (`CSI 22;0 t` push, `CSI 23;0 t` pop),
//! which terminals that cannot read their own title still implement.

use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;

use crate::actions::Suspend;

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

/// The sequence of the title currently set, shared with [`Retitle`].
#[derive(Debug, Clone, Default)]
pub struct CurrentTitle(Arc<Mutex<Option<String>>>);

impl CurrentTitle {
    fn get(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn put(&self, sequence: Option<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = sequence;
    }
}

/// A [`Suspend`] that sets our title again after the child (an editor, a
/// shell, a plugin), which may have set its own.
pub struct Retitle<S> {
    inner: S,
    title: CurrentTitle,
    out: fn() -> Box<dyn Write>,
}

impl<S> Retitle<S> {
    /// Wrap `inner`; `out` opens the terminal.
    pub fn new(inner: S, title: CurrentTitle, out: fn() -> Box<dyn Write>) -> Self {
        Self { inner, title, out }
    }
}

impl<S: Suspend> Suspend for Retitle<S> {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()> {
        let (title, out) = (self.title.clone(), self.out);
        self.inner.run(Box::new(move || {
            job();
            if let Some(s) = title.get() {
                let mut out = out();
                let _ = out.write_all(s.as_bytes());
                let _ = out.flush();
            }
        }))
    }
}

/// Writes title sequences to a terminal (or any writer, in tests).
pub struct TerminalTitle {
    out: Box<dyn Write + Send>,
    last: Option<(String, String)>,
    pushed: bool,
    current: CurrentTitle,
}

impl TerminalTitle {
    /// A title writer over `out`.
    pub fn new(out: Box<dyn Write + Send>) -> Self {
        Self {
            out,
            last: None,
            pushed: false,
            current: CurrentTitle::default(),
        }
    }

    /// A handle on the title being shown (see [`Retitle`]).
    pub fn current(&self) -> CurrentTitle {
        self.current.clone()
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
        let sequence = set_sequence(context, namespace);
        self.emit(&sequence);
        self.current.put(Some(sequence));
        self.last = Some(now);
    }

    /// Restore the title that was there before [`TerminalTitle::set`].
    pub fn restore(&mut self) {
        if std::mem::take(&mut self.pushed) {
            self.emit(POP);
        }
        self.last = None;
        self.current.put(None);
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
