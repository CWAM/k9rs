//! What leaves the UI: copies to the clipboard and saved tables.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use k9rs_config::paths;
use k9rs_core::fs::write_new_private;
use k9rs_core::{Action, escape_untrusted};
use k9rs_tui::Component;

use super::Root;
use crate::clipboard::Method;

impl Root {
    /// Copy `text` and say so on the status line. Most of it comes from the
    /// cluster and may be pasted into a shell, so control, bidi and zero-width
    /// characters are made visible here, for every copy.
    pub(super) fn copy(&mut self, what: &str, text: &str) -> Vec<Action> {
        // Windows line endings (decoded Secrets) are line ends, not hazards.
        let text = if text.contains("\r\n") {
            Cow::Owned(text.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(text)
        };
        let text = escape_untrusted(&text);
        let Some(cb) = &mut self.clipboard else {
            return vec![Action::Error("no clipboard available".into())];
        };
        vec![match cb.copy(&text) {
            Ok(Method::System) => Action::Status(format!("copied {what}")),
            Ok(Method::Osc52) => Action::Status(format!("copied {what} (via terminal)")),
            Err(e) => Action::Error(format!("copy failed: {e}")),
        }]
    }

    /// `ctrl-s`: the table as CSV, named like k9s' screen dumps.
    pub(super) fn save_table(&mut self) -> Vec<Action> {
        let (Some(env), Some(csv)) = (&self.screen_dumps, self.shell.export_csv()) else {
            return vec![Action::Error("nowhere to save the table".into())];
        };
        let header = &self.shell.header.info;
        let dir = paths::screen_dump_dir(
            env,
            &self.prefs.screen_dump_dir,
            Some((&header.cluster, &header.context)),
        );
        let resource = self.top_gvr().map_or("table", |g| g.resource.as_str());
        // Cluster-scoped rows carry no namespace, and neither does the name.
        let cluster_wide = self
            .shell
            .selection()
            .and_then(|s| s.key)
            .is_some_and(|k| k.namespace.is_none());
        let namespace = if cluster_wide {
            None
        } else {
            Some(header.namespace.as_str())
        };
        match write_dump(&dir, resource, namespace, &csv) {
            Ok(path) => vec![Action::Status(format!("saved {}", path.display()))],
            Err(e) => vec![Action::Error(format!("cannot save the table: {e}"))],
        }
    }
}

/// Write `<resource>[-<namespace>]-<nanos>.csv` in `dir`, readable by the
/// user only. Cell text comes from the cluster, so control and hidden
/// characters are written as `<U+XXXX>`.
pub(super) fn write_dump(
    dir: &Path,
    resource: &str,
    namespace: Option<&str>,
    csv: &str,
) -> std::io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let stem = match namespace {
        Some(ns) => format!("{resource}-{ns}-{nanos}"),
        None => format!("{resource}-{nanos}"),
    };
    let path = dir.join(format!(
        "{}.csv",
        paths::sanitize_name(&stem).to_lowercase()
    ));
    write_new_private(&path, escape_untrusted(csv).as_bytes())?;
    Ok(path)
}
