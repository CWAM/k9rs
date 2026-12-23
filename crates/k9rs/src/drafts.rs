//! Kept edits. An edit or a new object that did not reach the cluster is saved
//! under `<state dir>/drafts`, and offered again the next time the same object
//! is edited or created.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use k9rs_config::paths::sanitize_name;
use serde_json::{Map, Value};

use crate::actions::Io;

/// Where drafts live; `None` keeps none (tests, no state directory).
#[derive(Debug, Clone, Default)]
pub struct Drafts {
    dir: Option<PathBuf>,
}

/// The place of one object's draft.
#[derive(Debug, Clone)]
pub struct Slot {
    path: Option<PathBuf>,
}

/// A kept edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The text as the user left it.
    pub text: String,
    /// For edits: the object's text the user started from.
    pub base: Option<String>,
}

impl Drafts {
    /// Drafts in `dir`.
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir }
    }

    /// The slot named by `parts` (context, operation, kind, namespace, name).
    pub fn slot(&self, parts: &[&str]) -> Slot {
        let name: Vec<String> = parts.iter().map(|p| sanitize_name(p)).collect();
        Slot {
            path: self
                .dir
                .as_ref()
                .map(|d| d.join(format!("{}.yaml", name.join("__")))),
        }
    }
}

fn base_path(path: &Path) -> PathBuf {
    path.with_extension("base")
}

/// Write `text` so that only the user can read it (it may hold secrets).
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    // A temporary file is private from the start (0600 on unix).
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

impl Slot {
    /// The draft, if one is kept.
    pub fn load(&self) -> Option<Draft> {
        let path = self.path.as_ref()?;
        Some(Draft {
            text: std::fs::read_to_string(path).ok()?,
            base: std::fs::read_to_string(base_path(path)).ok(),
        })
    }

    /// Keep `draft`; the path it is at, or `None` if drafts are off.
    pub fn save(&self, draft: &Draft) -> io::Result<Option<&Path>> {
        let Some(path) = &self.path else {
            return Ok(None);
        };
        match &draft.base {
            Some(base) => write_private(&base_path(path), base)?,
            None => remove(&base_path(path)),
        }
        write_private(path, &draft.text)?;
        Ok(Some(path))
    }

    /// Forget the draft.
    pub fn remove(&self) {
        if let Some(path) = &self.path {
            remove(path);
            remove(&base_path(path));
        }
    }

    /// Keep `draft` if there is one and say where, after `message`.
    pub fn keep(&self, message: String, draft: Option<&Draft>) -> String {
        let Some(draft) = draft else { return message };
        match self.save(draft) {
            Ok(Some(path)) => format!("{message}; your text is kept in {}", path.display()),
            Ok(None) => message,
            Err(e) => format!("{message}; the draft could not be saved: {e}"),
        }
    }

    /// Ask what to do about a kept draft of `what`. `None`: do nothing at all;
    /// `Some(None)`: there is none, or it was discarded.
    pub async fn offer(&self, io: &Io, what: &str) -> Option<Option<Draft>> {
        let (Some(draft), Some(path)) = (self.load(), self.path.as_ref()) else {
            return Some(None);
        };
        let picker = k9rs_tui::PickerDialog::new(
            "Unfinished edit",
            vec![
                "Reopen the draft".into(),
                "Discard it and start afresh".into(),
                "Cancel".into(),
            ],
        )
        .with_lines(vec![
            format!("A draft of {what} is kept in"),
            path.display().to_string(),
        ]);
        match io.ask(picker).await {
            Some(k9rs_tui::DialogValue::Picked(0)) => Some(Some(draft)),
            Some(k9rs_tui::DialogValue::Picked(1)) => {
                self.remove();
                Some(None)
            }
            _ => None,
        }
    }
}

fn remove(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, path = %path.display(), "cannot remove a draft");
    }
}

/// The changes between `base` and `mine`, made to `theirs`: what the user did
/// not touch follows the current object. Lists are taken whole.
pub fn rebase(base: &Value, mine: &Value, theirs: &Value) -> Value {
    if mine == base {
        return theirs.clone();
    }
    let (Value::Object(base), Value::Object(mine), Value::Object(theirs)) = (base, mine, theirs)
    else {
        return mine.clone();
    };
    let mut out = Map::new();
    let keys = theirs
        .keys()
        .chain(mine.keys().filter(|k| !theirs.contains_key(*k)));
    for key in keys {
        let value = match (base.get(key), mine.get(key), theirs.get(key)) {
            (Some(b), Some(m), Some(t)) => Some(rebase(b, m, t)),
            // Removed by the user.
            (Some(_), None, _) => None,
            // Added by the user.
            (None, Some(m), _) => Some(m.clone()),
            // Removed on the server: stays removed unless the user changed it.
            (Some(b), Some(m), None) => (m != b).then(|| m.clone()),
            (None, None, t) => t.cloned(),
        };
        if let Some(v) = value {
            out.insert(key.clone(), v);
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn drafts_round_trip_privately_and_go_away() {
        let tmp = tempfile::tempdir().unwrap();
        let drafts = Drafts::new(Some(tmp.path().join("drafts")));
        let slot = drafts.slot(&["ctx/../x", "edit", "v1/configmaps", "ns", "a"]);
        assert_eq!(slot.load(), None);
        let draft = Draft {
            text: "a: 2\n".into(),
            base: Some("a: 1\n".into()),
        };
        let path = slot.save(&draft).unwrap().unwrap().to_owned();
        assert!(path.starts_with(tmp.path().join("drafts")), "{path:?}");
        assert_eq!(path.parent(), Some(tmp.path().join("drafts").as_path()));
        assert_eq!(slot.load(), Some(draft));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
        }
        slot.remove();
        assert_eq!(slot.load(), None);
        assert_eq!(Drafts::default().slot(&["a"]).keep("x".into(), None), "x");
    }

    #[test]
    fn rebase_keeps_only_what_the_user_changed() {
        let base = json!({"a": 1, "b": 1, "gone": 1, "m": {"x": 1, "y": 1}});
        let mine = json!({"a": 2, "b": 1, "m": {"x": 1, "y": 2}, "new": 3});
        let theirs = json!({"a": 1, "b": 9, "gone": 1, "m": {"x": 9, "y": 1}, "other": 4});
        assert_eq!(
            rebase(&base, &mine, &theirs),
            json!({"a": 2, "b": 9, "m": {"x": 9, "y": 2}, "other": 4, "new": 3})
        );
    }
}
