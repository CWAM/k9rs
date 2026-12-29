//! Saving the buffer to a file.

use std::path::{Path, PathBuf};

use k9rs_core::Action;
use k9rs_core::fs::write_new_private;

use super::LogView;

/// What a mark reads as in a saved file.
pub(super) const SAVED_MARK: &str = "----------------------------------------";

fn file_safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

impl LogView {
    /// Write the buffer to `dir/<ns>_<pod>_<time>.log` and return the path.
    /// Lines carry their timestamp (RFC 3339, UTC) and, for multi-source views,
    /// their source.
    pub fn save_to(&self, dir: &Path) -> std::io::Result<PathBuf> {
        if dir.as_os_str().is_empty() {
            return Err(std::io::Error::other("no screen dump directory"));
        }
        let stamp = (self.now)().strftime("%Y%m%dT%H%M%SZ").to_string();
        let stem = format!(
            "{}_{}_{stamp}",
            file_safe_name(&self.cfg.namespace),
            file_safe_name(&self.cfg.pod)
        );
        let mut out = String::new();
        for e in &self.ring {
            if e.mark {
                out.push_str(SAVED_MARK);
                out.push('\n');
                continue;
            }
            if let Some(ts) = e.ts {
                out.push_str(&ts.to_string());
                out.push(' ');
            }
            if self.cfg.show_source && !e.source.is_empty() {
                out.push('[');
                out.push_str(&e.source);
                out.push_str("] ");
            }
            out.push_str(&e.text);
            out.push('\n');
        }
        // Logs often carry credentials: private, and never over what is there
        // (a second save within a second gets a number).
        let mut n = 1;
        loop {
            let name = match n {
                1 => format!("{stem}.log"),
                _ => format!("{stem}_{n}.log"),
            };
            let path = dir.join(name);
            match write_new_private(&path, out.as_bytes()) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                done => return done.map(|()| path),
            }
        }
    }

    /// Save the buffer and say where.
    pub(super) fn save(&self) -> Vec<Action> {
        let msg = match self.save_to(&self.cfg.save_dir) {
            Ok(p) => Action::Status(format!("saved {}", p.display())),
            Err(e) => Action::Error(format!("cannot save log: {e}")),
        };
        vec![msg, Action::Render]
    }
}
