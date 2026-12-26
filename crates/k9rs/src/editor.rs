//! `e`: edit an object in `$EDITOR` and apply the result with server-side
//! apply (ADR-0004).
//!
//! Flow: [`k9rs_kube::ops::edit_prepare`] → temp `.yaml` file →
//! suspend the TUI → editor → resume → compare → [`edit_apply`]. Failures are
//! handled like `kubectl edit`, plus conflict handling kubectl lacks:
//!
//! * invalid YAML (or a server validation error): the editor reopens with the
//!   error prepended as `# ` comment lines; saving without changes aborts;
//! * field conflicts: a picker offers *force* / *re-edit* / *cancel*;
//! * the object changed meanwhile ([`OpError::Stale`]): offer to carry the
//!   changes over to the fresh object;
//! * anything typed that is not applied is kept as a draft ([`crate::drafts`])
//!   and offered at the next edit of the object.

use std::io::Write as _;
use std::path::Path;

use k9rs_core::Gvr;
use k9rs_kube::ops::{ApplyOpts, FieldConflict, OpError, edit_apply, edit_prepare};
use k9rs_plugin::split_words;
use k9rs_resources::sanitize;
use k9rs_tui::{ConfirmDialog, DialogValue, PickerDialog};
use kube::Client;
use serde_json::Value;

use crate::actions::{Io, Runtime, suspended};
use crate::cluster;
use crate::drafts::{self, Draft, Slot};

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

/// Above a Secret that has a last-applied annotation, which is not shown.
const HIDDEN_NOTE: &str = "\
# The last-applied-configuration annotation is left out: it repeats the values.
# It stays on the Secret as it is.
";

/// The text to edit `obj` as, and whether something is left out of it.
///
/// A Secret's last-applied annotation can hold its values in plain text, so it
/// is not put in the buffer. Only what differs between this text and the edited
/// one is sent ([`edit_apply`]), so the annotation stays on the object.
fn edit_text(obj: &Value, gvr: &Gvr) -> (String, bool) {
    let mut shown = obj.clone();
    let hidden = sanitize::drop_secret_last_applied(&mut shown, gvr);
    // An empty map left behind would only puzzle.
    if hidden
        && let Some(meta) = shown.get_mut("metadata").and_then(Value::as_object_mut)
        && meta
            .get("annotations")
            .and_then(Value::as_object)
            .is_some_and(serde_json::Map::is_empty)
    {
        meta.remove("annotations");
    }
    (edit_prepare(&shown), hidden)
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

/// What the editor left behind.
pub(crate) struct Edited {
    /// The file's content.
    pub text: String,
    /// The editor exited successfully.
    pub ok: bool,
}

/// Run the editor on `text`.
pub(crate) async fn run_editor(rt: &Runtime, text: &str) -> Result<Edited, String> {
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
    std::fs::read_to_string(file.path())
        .map(|text| Edited {
            text,
            ok: status.success(),
        })
        .map_err(|e| format!("cannot read the edited file: {e}"))
}

/// Ask before sending a draft that was reopened and not changed: quitting the
/// editor without saving must not apply it.
pub(crate) async fn confirm_draft(io: &Io, verb: &str) -> bool {
    io.ask(ConfirmDialog::new(
        "Unchanged draft",
        vec![format!("{verb} the draft as it is?")],
    ))
    .await
    .is_some()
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
/// Whatever the user typed and did not reach the cluster is kept in `slot`.
pub async fn edit_object(
    client: &Client,
    rt: &Runtime,
    io: &Io,
    gvr: &Gvr,
    ns: Option<&str>,
    obj: Value,
    slot: &Slot,
) {
    let name = obj
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let what = match ns {
        Some(ns) => format!("{} {ns}/{name}", gvr.resource),
        None => format!("{} {name}", gvr.resource),
    };
    let Some(draft) = slot.offer(io, &what).await else {
        return io.status("edit cancelled; the draft is kept");
    };
    let (original, hidden) = edit_text(&obj, gvr);
    let mut session = Session {
        original,
        hidden,
        working: String::new(),
        reopened: false,
        draft: None,
    };
    session.working.clone_from(&session.original);
    if let Some(draft) = draft {
        session.reopen(draft);
    }
    match session.run(client, rt, io, gvr, ns, &name).await {
        End::Done(text) => {
            slot.remove();
            io.status(text);
        }
        End::Status(text) => io.status(slot.keep(text, session.draft.as_ref())),
        End::Error(text) => io.error(slot.keep(text, session.draft.as_ref())),
    }
}

/// How an edit ended.
enum End {
    /// Applied, or there is nothing to keep.
    Done(String),
    Status(String),
    Error(String),
}

struct Session {
    /// What changes are measured against.
    original: String,
    /// The buffer says that something is left out.
    hidden: bool,
    /// What the editor opens with.
    working: String,
    /// `working` is a draft the user has not seen again yet.
    reopened: bool,
    /// The user's latest text, if it differs from where they started.
    draft: Option<Draft>,
}

impl Session {
    /// Carry a draft's changes over to the object as it is now.
    fn reopen(&mut self, draft: Draft) {
        self.reopened = true;
        self.draft = Some(draft.clone());
        let base = draft.base.unwrap_or_else(|| self.original.clone());
        let parse = |t: &str| serde_saphyr::from_str::<Value>(t).ok();
        let rebased = match (parse(&base), parse(&draft.text), parse(&self.original)) {
            // Nothing changed meanwhile: keep the text, comments and all.
            (Some(b), _, Some(now)) if b == now => Some(draft.text.clone()),
            (Some(b), Some(mine), Some(now)) => {
                serde_saphyr::to_string(&drafts::rebase(&b, &mine, &now)).ok()
            }
            _ => None,
        };
        if let Some(text) = rebased {
            self.working = text;
        } else {
            // Not YAML: the server will say if the object moved on.
            self.original = base;
            self.working = draft.text;
        }
    }

    async fn run(
        &mut self,
        client: &Client,
        rt: &Runtime,
        io: &Io,
        gvr: &Gvr,
        ns: Option<&str>,
        name: &str,
    ) -> End {
        let mut last_rejected: Option<String> = None;
        loop {
            let note = if self.hidden { HIDDEN_NOTE } else { "" };
            let edited = match run_editor(rt, &format!("{note}{}", self.working)).await {
                Ok(e) => e,
                Err(e) => return End::Error(e),
            };
            let cleaned = strip_banner(&edited.text);
            let unchanged_draft = self.reopened && cleaned.trim() == self.working.trim();
            if !cleaned.trim().is_empty() && cleaned.trim() != self.original.trim() {
                self.draft = Some(Draft {
                    text: cleaned.clone(),
                    base: Some(self.original.clone()),
                });
            }
            if !edited.ok {
                return End::Error("the editor exited with an error; nothing applied".into());
            }
            if cleaned.trim().is_empty() {
                return End::Status("edit cancelled: the file is empty".into());
            }
            if cleaned.trim() == self.original.trim() {
                return End::Done("no changes".into());
            }
            if last_rejected.as_deref() == Some(cleaned.trim()) {
                return End::Status("edit cancelled: no changes since the last error".into());
            }
            if unchanged_draft && !confirm_draft(io, "Apply").await {
                return End::Status("edit cancelled".into());
            }
            // The mode may have changed while the editor was open.
            if !io.writable(false, "edit") {
                return End::Status("edit cancelled".into());
            }
            self.reopened = false;
            let apply = |force_conflicts| {
                let opts = ApplyOpts {
                    force_conflicts,
                    ..ApplyOpts::default()
                };
                let (original, cleaned) = (&self.original, &cleaned);
                async move { edit_apply(client, gvr, ns, original, cleaned, &opts).await }
            };
            match apply(false).await {
                Ok(out) if out.message.starts_with("No changes") => {
                    return End::Done("no changes".into());
                }
                Ok(out) => return End::Done(out.message),
                Err(OpError::Invalid(msg)) => {
                    last_rejected = Some(cleaned.trim().to_owned());
                    self.working = with_banner(&msg, &cleaned);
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
                        // Apply again without reopening the editor.
                        Some(DialogValue::Picked(0)) if io.writable(false, "edit") => {
                            match apply(true).await {
                                Ok(out) => return End::Done(out.message),
                                Err(e) => return End::Error(e.to_string()),
                            }
                        }
                        Some(DialogValue::Picked(1)) => self.working = cleaned,
                        _ => return End::Status("edit cancelled".into()),
                    }
                }
                Err(OpError::Stale(msg)) => {
                    let picker = PickerDialog::new(
                        "Object changed",
                        vec![
                            "Re-edit the current object with my changes".into(),
                            "Cancel".into(),
                        ],
                    )
                    .with_lines(vec![
                        "The object was modified while you edited it.".into(),
                        crate::actions::one_line(&msg),
                    ]);
                    if io.ask(picker).await != Some(DialogValue::Picked(0)) {
                        return End::Status("edit cancelled".into());
                    }
                    match cluster::fetch_object(client, gvr, ns, name).await {
                        Ok(fresh) => {
                            (self.original, self.hidden) = edit_text(&fresh, gvr);
                            self.working.clone_from(&self.original);
                            if let Some(draft) = self.draft.clone() {
                                self.reopen(draft);
                            }
                            last_rejected = None;
                        }
                        Err(e) => return End::Error(e),
                    }
                }
                Err(e) => return End::Error(e.to_string()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::env_of;

    #[test]
    fn editor_resolution_order() {
        assert_eq!(resolve_editor(env_of(&[])), "vi");
        assert_eq!(resolve_editor(env_of(&[("EDITOR", "nano")])), "nano");
        assert_eq!(
            resolve_editor(env_of(&[("EDITOR", "nano"), ("KUBE_EDITOR", "code -w")])),
            "code -w"
        );
        assert_eq!(
            resolve_editor(env_of(&[("KUBE_EDITOR", "  "), ("EDITOR", "e")])),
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
    fn a_secrets_last_applied_annotation_is_not_put_in_the_buffer() {
        let obj = serde_json::json!({"apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "s", "annotations": {
                "kubectl.kubernetes.io/last-applied-configuration":
                    "{\"stringData\":{\"p\":\"hunter2\"}}"}},
            "data": {"p": "aHVudGVyMg=="}});
        let (text, hidden) = edit_text(&obj, &Gvr::core("v1", "secrets"));
        assert!(hidden);
        assert!(
            !text.contains("hunter2") && !text.contains("annotations"),
            "{text}"
        );
        assert!(text.contains("aHVudGVyMg=="));
        // The note is a comment the edit drops again.
        assert_eq!(strip_banner(&format!("{HIDDEN_NOTE}{text}")), text);
        // Other kinds are shown as they are.
        let mut cm = obj;
        cm["kind"] = "ConfigMap".into();
        let (text, hidden) = edit_text(&cm, &Gvr::core("v1", "configmaps"));
        assert!(!hidden && text.contains("hunter2"), "{text}");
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
