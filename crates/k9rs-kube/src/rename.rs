//! Renaming a context in the kubeconfig that defines it, like
//! `kubectl config rename-context`, but without rewriting the file.
//!
//! Re-serialising the YAML would lose comments and layout, so only the name
//! scalars are replaced, and a replacement is kept only if the file then parses
//! to exactly the old document with that one value changed. Whatever this
//! cannot prove (an anchor, several documents) is refused, not guessed.

use std::fmt;
use std::path::{Path, PathBuf};

use k9rs_core::fs::{write_atomic, write_atomic_private};
use kube::config::Kubeconfig;
use serde_json::Value;

use crate::kubeconfig::Kubeconfigs;

/// Places of the old name that are tried before giving up.
const MAX_CANDIDATES: usize = 2000;

/// Why a context cannot be, or was not, renamed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameError(String);

impl fmt::Display for RenameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RenameError {}

fn fail<T>(why: impl Into<String>) -> Result<T, RenameError> {
    Err(RenameError(why.into()))
}

/// One file to be written.
struct Edit {
    /// The file itself, links followed.
    path: PathBuf,
    before: String,
    after: String,
}

/// A rename that has been worked out and not yet written.
pub struct ContextRename {
    edits: Vec<Edit>,
    shadowed: Vec<PathBuf>,
}

// The file contents hold credentials.
impl fmt::Debug for ContextRename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextRename")
            .field("files", &self.files())
            .finish_non_exhaustive()
    }
}

/// `<path><suffix>`.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn read(path: &Path) -> Result<String, RenameError> {
    std::fs::read_to_string(path)
        .map_err(|e| RenameError(format!("cannot read {}: {e}", path.display())))
}

fn parse(path: &Path, text: &str) -> Result<Value, RenameError> {
    serde_saphyr::from_str(text).map_err(|_| {
        // The parser's message can quote the file, which holds credentials.
        RenameError(format!(
            "{} is not a single YAML document; rename it by hand",
            path.display()
        ))
    })
}

/// The index of the context `name` in `doc`.
fn context_at(doc: &Value, name: &str) -> Option<usize> {
    let list = doc.get("contexts")?.as_array()?;
    list.iter().position(|c| c["name"] == name)
}

/// The byte offset of the occurrence of `old` in `text` that, replaced, makes
/// the document `wanted`, and what to put there.
fn locate(text: &str, old: &str, new: &str, wanted: &Value) -> Option<(usize, String)> {
    let forms = [new.to_owned(), format!("\"{new}\"")];
    text.match_indices(old)
        .take(MAX_CANDIDATES)
        .find_map(|(at, _)| {
            forms.iter().find_map(|form| {
                let changed = replace(text, at, old.len(), form);
                let doc: Value = serde_saphyr::from_str(&changed).ok()?;
                (doc == *wanted).then(|| (at, form.clone()))
            })
        })
}

fn replace(text: &str, at: usize, len: usize, with: &str) -> String {
    let mut out = text.to_owned();
    out.replace_range(at..at + len, with);
    out
}

/// `text` with the context `old` called `new`, where `context` says whether it
/// is defined here and `current` whether `current-context` is to follow.
fn rewrite(
    path: &Path,
    text: &str,
    (old, new): (&str, &str),
    context: bool,
    current: bool,
) -> Result<String, RenameError> {
    let doc = parse(path, text)?;
    let mut wanted = doc.clone();
    let mut spots = Vec::new();
    let find = |one: Value| {
        locate(text, old, new, &one).ok_or_else(|| {
            RenameError(format!(
                "cannot find where {} writes the name; rename it by hand",
                path.display()
            ))
        })
    };
    if context {
        let Some(i) = context_at(&doc, old) else {
            return fail(format!("{} no longer defines {old}", path.display()));
        };
        wanted["contexts"][i]["name"] = new.into();
        let mut one = doc.clone();
        one["contexts"][i]["name"] = new.into();
        spots.push(find(one)?);
    }
    if current {
        wanted["current-context"] = new.into();
        let mut one = doc.clone();
        one["current-context"] = new.into();
        spots.push(find(one)?);
    }
    // From the end, so that earlier offsets stay good.
    spots.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let after = spots.iter().fold(text.to_owned(), |t, (at, form)| {
        replace(&t, *at, old.len(), form)
    });
    if parse(path, &after)? != wanted || Kubeconfig::from_yaml(&after).is_err() {
        return fail(format!(
            "{} cannot be edited safely; rename it by hand",
            path.display()
        ));
    }
    Ok(after)
}

impl Kubeconfigs {
    /// Work out how to rename the context `old` to `new`, reading the loaded
    /// files afresh. Nothing is written.
    ///
    /// # Errors
    /// A name that is unusable or taken, a context that none of the loaded
    /// files defines, or a file that cannot be edited safely.
    pub fn plan_context_rename(&self, old: &str, new: &str) -> Result<ContextRename, RenameError> {
        if new.is_empty()
            || new
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || "\"'\\".contains(c))
        {
            return fail("a context name has no spaces, quotes or backslashes");
        }
        if new == old {
            return fail("that is its name already");
        }
        let mut files = Vec::new();
        for source in self.sources() {
            // Through a link: replacing the link would orphan its target.
            let path = std::fs::canonicalize(source)
                .map_err(|e| RenameError(format!("cannot open {}: {e}", source.display())))?;
            let text = read(&path)?;
            let doc = parse(&path, &text)?;
            if context_at(&doc, new).is_some() {
                return fail(format!("{new} already exists in {}", path.display()));
            }
            files.push((path, text, doc));
        }
        let mut defining = files
            .iter()
            .enumerate()
            .filter(|(_, (_, _, doc))| context_at(doc, old).is_some())
            .map(|(i, _)| i);
        let Some(home) = defining.next() else {
            return fail(format!("{old} is not defined in a file k9rs read"));
        };
        let shadowed = defining.map(|i| files[i].0.clone()).collect();
        // The first file that sets it decides, as for kubectl.
        let effective = files.iter().position(|(_, _, doc)| {
            doc["current-context"]
                .as_str()
                .is_some_and(|c| !c.is_empty())
        });
        let mut edits = Vec::new();
        for (i, (path, before, doc)) in files.into_iter().enumerate() {
            let context = i == home;
            let current =
                (context || Some(i) == effective) && doc["current-context"].as_str() == Some(old);
            if !context && !current {
                continue;
            }
            let after = rewrite(&path, &before, (old, new), context, current)?;
            edits.push(Edit {
                path,
                before,
                after,
            });
        }
        Ok(ContextRename { edits, shadowed })
    }
}

/// Holds kubectl's `<file>.lock` while the file is written.
struct Lock(PathBuf);

impl Lock {
    fn take(path: &Path) -> Result<Self, RenameError> {
        let lock = beside(path, ".lock");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .map_err(|e| RenameError(format!("cannot lock {}: {e}", lock.display())))?;
        Ok(Self(lock))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write(path: &Path, text: &str) -> Result<(), RenameError> {
    std::fs::metadata(path)
        .and_then(|m| write_atomic(path, text.as_bytes(), Some(m.permissions())))
        .map_err(|e| RenameError(format!("cannot write {}: {e}", path.display())))
}

impl ContextRename {
    /// The files that will be written.
    #[must_use]
    pub fn files(&self) -> Vec<&Path> {
        self.edits.iter().map(|e| e.path.as_path()).collect()
    }

    /// Files with another definition of the old name, hidden so far by the one
    /// being renamed: it will show up once that is gone.
    #[must_use]
    pub fn shadowed(&self) -> &[PathBuf] {
        &self.shadowed
    }

    /// Write the files, each through a temporary file and after copying it to
    /// `<file>.bak` (readable by the user only). Returns the backups.
    ///
    /// # Errors
    /// A file that changed since it was planned, is locked, or cannot be
    /// written; files already written are then put back.
    pub fn apply(&self) -> Result<Vec<PathBuf>, RenameError> {
        let mut locks = Vec::new();
        for e in &self.edits {
            locks.push(Lock::take(&e.path)?);
            if read(&e.path)? != e.before {
                return fail(format!("{} changed meanwhile; try again", e.path.display()));
            }
        }
        let mut backups = Vec::new();
        for e in &self.edits {
            let bak = beside(&e.path, ".bak");
            // Not through a link somebody left at that name.
            if bak.is_symlink() {
                return fail(format!("{} is a link; not overwriting it", bak.display()));
            }
            write_atomic_private(&bak, e.before.as_bytes())
                .map_err(|err| RenameError(format!("cannot write {}: {err}", bak.display())))?;
            backups.push(bak);
        }
        for (i, e) in self.edits.iter().enumerate() {
            if let Err(err) = write(&e.path, &e.after) {
                for done in &self.edits[..i] {
                    let _ = write(&done.path, &done.before);
                }
                return Err(err);
            }
        }
        Ok(backups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "\
# my clusters
apiVersion: v1
kind: Config
current-context: dev   # the usual one
clusters:
- name: dev
  cluster: {server: 'https://dev'}
contexts:
- context: {cluster: dev, user: dev}
  name: dev
- name: \"prod\"
  context:
    cluster: dev
    user: dev
users:
- name: dev
  user: {token: dev}
";

    fn load(texts: &[&str]) -> (tempfile::TempDir, Kubeconfigs, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let p = dir.path().join(format!("kc{i}"));
                std::fs::write(&p, t).unwrap();
                std::fs::canonicalize(p).unwrap()
            })
            .collect();
        let k = Kubeconfigs::load(&paths).unwrap();
        (dir, k, paths)
    }

    #[test]
    fn only_the_names_of_the_context_change() {
        let (_dir, k, paths) = load(&[FIRST]);
        let plan = k.plan_context_rename("dev", "development").unwrap();
        assert_eq!(plan.files(), [paths[0].as_path()]);
        let backups = plan.apply().unwrap();
        let expected = FIRST
            .replace("current-context: dev ", "current-context: development ")
            .replace("  name: dev\n- name", "  name: development\n- name");
        assert_eq!(read(&paths[0]).unwrap(), expected);
        assert_eq!(read(&backups[0]).unwrap(), FIRST);
        assert!(!beside(&paths[0], ".lock").exists());
        // A quoted name keeps its quotes.
        let k = k.reload().unwrap();
        k.plan_context_rename("prod", "live")
            .unwrap()
            .apply()
            .unwrap();
        assert!(read(&paths[0]).unwrap().contains("- name: \"live\"\n"));
    }

    #[test]
    fn json_and_names_that_need_quotes() {
        let json = r#"{"current-context":"a","contexts":[{"name":"a","context":{"cluster":"a","user":"a"}}]}"#;
        let (_dir, k, paths) = load(&[json]);
        k.plan_context_rename("a", "b").unwrap().apply().unwrap();
        assert_eq!(
            read(&paths[0]).unwrap(),
            json.replace(r#""current-context":"a""#, r#""current-context":"b""#)
                .replace(r#""name":"a""#, r#""name":"b""#)
        );
        let k = k.reload().unwrap();
        k.plan_context_rename("b", "true").unwrap().apply().unwrap();
        assert!(read(&paths[0]).unwrap().contains(r#""name":"true""#));
    }

    #[test]
    fn current_context_follows_in_the_file_that_sets_it() {
        let first = "current-context: dev\n";
        let second = "contexts:\n- name: dev\n  context: {cluster: c, user: u}\n";
        let (_dir, k, paths) = load(&[first, second, second]);
        let plan = k.plan_context_rename("dev", "new").unwrap();
        assert_eq!(plan.files(), [paths[0].as_path(), paths[1].as_path()]);
        assert_eq!(plan.shadowed(), [paths[2].clone()]);
        plan.apply().unwrap();
        assert_eq!(read(&paths[0]).unwrap(), "current-context: new\n");
        assert_eq!(read(&paths[2]).unwrap(), second);
    }

    #[test]
    fn what_is_unsafe_is_refused() {
        let (_dir, k, paths) = load(&[FIRST]);
        for (old, new, why) in [
            ("dev", "prod", "already exists"),
            ("dev", "a b", "no spaces"),
            ("dev", "dev", "already"),
            ("gone", "x", "not defined"),
        ] {
            let e = k.plan_context_rename(old, new).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        // The file changes while the user is asked.
        let plan = k.plan_context_rename("dev", "x").unwrap();
        std::fs::write(&paths[0], format!("{FIRST}# more\n")).unwrap();
        assert!(plan.apply().unwrap_err().to_string().contains("changed"));
        assert!(read(&paths[0]).unwrap().ends_with("# more\n"));
        // kubectl is writing it.
        std::fs::write(&paths[0], FIRST).unwrap();
        std::fs::write(beside(&paths[0], ".lock"), "").unwrap();
        assert!(plan.apply().unwrap_err().to_string().contains("lock"));
        assert!(beside(&paths[0], ".lock").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_stays_a_link_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        std::fs::write(&real, FIRST).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let k = Kubeconfigs::load(&[&link]).unwrap();
        let bak = k.plan_context_rename("dev", "x").unwrap().apply().unwrap();
        assert!(link.is_symlink());
        assert!(read(&real).unwrap().contains("current-context: x"));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&real), mode(&bak[0])), (0o640, 0o600));
    }
}
