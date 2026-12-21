//! `e`: edit an object in `$EDITOR` and apply the result with server-side
//! apply (ADR-0004).
//!
//! Flow: [`edit_prepare`](k9rs_kube::ops::edit_prepare) → temp `.yaml` file →
//! suspend the TUI → editor → resume → compare → [`edit_apply`]. Failures are
//! handled like `kubectl edit`, plus conflict handling kubectl lacks:
//!
//! * invalid YAML (or a server validation error): the editor reopens with the
//!   error prepended as `# ` comment lines; saving without changes aborts;
//! * field conflicts: a picker offers *force* / *re-edit* / *cancel*;
//! * the object changed meanwhile ([`OpError::Stale`]): offer to re-edit the
//!   fresh object.

use std::io::Write as _;
use std::path::Path;

use k9rs_core::Gvr;
use k9rs_kube::ops::{ApplyOpts, FieldConflict, OpError, edit_apply, edit_prepare};
use k9rs_plugin::split_words;
use k9rs_tui::{DialogValue, PickerDialog};
use kube::Client;
use serde_json::Value;

use crate::actions::{Io, Runtime, suspended};
use crate::cluster;

/// The editor command line: `$KUBE_EDITOR`, then `$EDITOR`, then `vi`.
/// `get` reads an environment variable (injected so tests need no globals).
pub fn resolve_editor(get: impl Fn(&str) -> Option<String>) -> String {
    ["KUBE_EDITOR", "EDITOR"]
        .iter()
        .find_map(|k| get(k).filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "vi".to_owned())
}

/// The editor command line as argv with `file` appended (`code -w` works).
pub fn editor_argv(editor: &str, file: &Path) -> Option<Vec<String>> {
    let mut words = split_words(editor).filter(|w| !w.is_empty())?;
    words.push(file.to_string_lossy().into_owned());
    Some(words)
}

/// Remove the leading `#` comment block (the error banner we may have added).
pub fn strip_banner(text: &str) -> String {
    let mut rest = text;
    while let Some(line_end) = rest
        .find('\n')
        .or_else(|| (!rest.is_empty()).then_some(rest.len()))
    {
        let line = &rest[..line_end];
        if line.starts_with('#') {
            rest = rest.get(line_end + 1..).unwrap_or("");
        } else {
            break;
        }
    }
    rest.to_owned()
}

/// Prefix `text` with `error` as `# ` comment lines.
pub fn with_banner(error: &str, text: &str) -> String {
    let mut out = String::from(
        "# The edited object was rejected. Fix the problems below, then save.\n# Saving without changes cancels the edit.\n#\n",
    );
    for l in error.lines() {
        out.push_str("# ");
        out.push_str(l);
        out.push('\n');
    }
    out.push('\n');
    out.push_str(text);
    out
}

/// Run the editor on `text` and return the edited text.
///
/// `Ok(None)` means the editor failed (non-zero exit): the edit is discarded.
async fn run_editor(rt: &Runtime, text: &str) -> Result<Option<String>, String> {
    let mut file = tempfile::Builder::new()
        .prefix("k9rs-edit-")
        .suffix(".yaml")
        .tempfile()
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|e| format!("cannot write temp file: {e}"))?;
    let argv = editor_argv(&rt.editor, file.path())
        .ok_or_else(|| format!("invalid editor command {:?}", rt.editor))?;
    let status = suspended(rt.suspend.as_ref(), move || {
        std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status()
    })
    .await
    .ok_or("the terminal could not be suspended")?
    .map_err(|e| format!("cannot start the editor: {e}"))?;
    if !status.success() {
        return Ok(None);
    }
    std::fs::read_to_string(file.path())
        .map(Some)
        .map_err(|e| format!("cannot read the edited file: {e}"))
}

fn conflict_lines(c: &[FieldConflict]) -> Vec<String> {
    let mut lines: Vec<String> = c
        .iter()
        .take(8)
        .map(|c| format!("{} (managed by {})", c.field, c.manager))
        .collect();
    if c.len() > 8 {
        lines.push(format!("… and {} more", c.len() - 8));
    }
    lines
}

/// The whole edit flow for `obj` (see the module docs). Reports through `io`.
pub async fn edit_object(
    client: &Client,
    rt: &Runtime,
    io: &Io,
    gvr: &Gvr,
    ns: Option<&str>,
    obj: Value,
) {
    let mut original = edit_prepare(&obj);
    let mut working = original.clone();
    let mut last_rejected: Option<String> = None;
    loop {
        let edited = match run_editor(rt, &working).await {
            Ok(Some(t)) => t,
            Ok(None) => return io.error("the editor exited with an error; edit discarded"),
            Err(e) => return io.error(e),
        };
        let cleaned = strip_banner(&edited);
        if cleaned.trim().is_empty() {
            return io.status("edit cancelled: the file is empty");
        }
        if cleaned.trim() == original.trim() {
            return io.status("no changes");
        }
        if last_rejected.as_deref() == Some(cleaned.trim()) {
            return io.status("edit cancelled: no changes since the last error");
        }
        match edit_apply(client, gvr, ns, &original, &cleaned, &ApplyOpts::default()).await {
            Ok(out) => {
                let text = if out.message.starts_with("No changes") {
                    "no changes".to_owned()
                } else {
                    out.message
                };
                return io.status(text);
            }
            Err(OpError::Invalid(msg)) => {
                last_rejected = Some(cleaned.trim().to_owned());
                working = with_banner(&msg, &cleaned);
            }
            Err(OpError::FieldConflicts(conflicts)) => {
                let picker = PickerDialog::new(
                    "Field conflicts",
                    vec![
                        "Force: take over these fields".into(),
                        "Re-edit".into(),
                        "Cancel".into(),
                    ],
                )
                .with_lines(conflict_lines(&conflicts))
                .with_selected(1);
                match io.ask(picker).await {
                    Some(DialogValue::Picked(0)) => {
                        // Apply again without reopening the editor.
                        match edit_apply(
                            client,
                            gvr,
                            ns,
                            &original,
                            &cleaned,
                            &ApplyOpts {
                                force_conflicts: true,
                                ..ApplyOpts::default()
                            },
                        )
                        .await
                        {
                            Ok(out) => return io.status(out.message),
                            Err(e) => return io.error(e.to_string()),
                        }
                    }
                    Some(DialogValue::Picked(1)) => working = cleaned,
                    _ => return io.status("edit cancelled"),
                }
            }
            Err(OpError::Stale(msg)) => {
                let picker = PickerDialog::new(
                    "Object changed",
                    vec![
                        "Re-edit the current object (my edits are dropped)".into(),
                        "Cancel".into(),
                    ],
                )
                .with_lines(vec![
                    "The object was modified while you edited it.".into(),
                    crate::actions::one_line(&msg),
                ]);
                match io.ask(picker).await {
                    Some(DialogValue::Picked(0)) => {
                        let name = obj
                            .pointer("/metadata/name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        match cluster::fetch_object(client, gvr, ns, name).await {
                            Ok(fresh) => {
                                original = edit_prepare(&fresh);
                                working = original.clone();
                                last_rejected = None;
                            }
                            Err(e) => return io.error(e),
                        }
                    }
                    _ => return io.status("edit cancelled"),
                }
            }
            Err(e) => return io.error(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_resolution_order() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(resolve_editor(env(&[])), "vi");
        assert_eq!(resolve_editor(env(&[("EDITOR", "nano")])), "nano");
        assert_eq!(
            resolve_editor(env(&[("EDITOR", "nano"), ("KUBE_EDITOR", "code -w")])),
            "code -w"
        );
        assert_eq!(
            resolve_editor(env(&[("KUBE_EDITOR", "  "), ("EDITOR", "e")])),
            "e"
        );
    }

    #[test]
    fn argv_splits_editor_words_and_appends_the_file() {
        let argv = editor_argv("code -w --folder 'a b'", Path::new("/tmp/x.yaml")).unwrap();
        assert_eq!(argv, ["code", "-w", "--folder", "a b", "/tmp/x.yaml"]);
        assert!(editor_argv("", Path::new("/tmp/x")).is_none());
        assert!(editor_argv("vim 'unclosed", Path::new("/tmp/x")).is_none());
    }

    #[test]
    fn banner_round_trip() {
        let text = "a: 1\nb: 2\n";
        let with = with_banner("line 1\nline 2", text);
        assert!(with.starts_with("# "));
        assert!(with.contains("# line 2\n"));
        assert_eq!(strip_banner(&with).trim_start(), text);
        assert_eq!(strip_banner(text), text);
        // A `#` line inside the document survives.
        assert_eq!(strip_banner("a: 1\n# keep\n"), "a: 1\n# keep\n");
    }
}
