//! The two changes k9rs makes to a kubeconfig: writing `current-context` back
//! (`k9rs.sync_kubectl_context`, here) and renaming a context ([`rename`]).
//!
//! Only the `current-context` line is rewritten, so comments, order and
//! formatting survive. The result is parsed and compared with the original
//! before it replaces the file, which happens with an atomic rename under the
//! `<file>.lock` that `kubectl` uses.

use k9rs_core::fs::write_atomic;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

pub mod rename;

/// Why the kubeconfig was left unchanged.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// No file defines the context.
    #[error("no kubeconfig file defines context {0:?}")]
    NotFound(String),
    /// Reading or writing failed (including a held lock).
    #[error("{}: {}", .0.display(), .1)]
    Io(PathBuf, std::io::Error),
    /// The file is not laid out in a way that can be edited safely.
    #[error("{}: cannot set current-context without rewriting the file", .0.display())]
    Unsupported(PathBuf),
}

/// What [`set_current_context`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    /// The file that now names the context.
    pub path: PathBuf,
    /// An earlier file that sets its own `current-context`; `kubectl` uses
    /// that one while both are loaded.
    pub shadowed_by: Option<PathBuf>,
}

fn parse(text: &str) -> Option<Value> {
    serde_saphyr::from_str(text).ok()
}

fn defines(config: &Value, context: &str) -> bool {
    config["contexts"]
        .as_array()
        .is_some_and(|a| a.iter().any(|c| c["name"] == context))
}

/// Set `current-context` to `context` in the first of `files` that defines it.
///
/// # Errors
/// [`SyncError`]; the file is unchanged in every error case.
pub fn set_current_context(files: &[PathBuf], context: &str) -> Result<Synced, SyncError> {
    let mut earlier = None;
    for path in files {
        let text = std::fs::read_to_string(path).map_err(|e| SyncError::Io(path.clone(), e))?;
        let Some(config) = parse(&text) else {
            continue;
        };
        if defines(&config, context) {
            rewrite(path, context)?;
            return Ok(Synced {
                path: path.clone(),
                shadowed_by: earlier,
            });
        }
        if earlier.is_none()
            && config["current-context"]
                .as_str()
                .is_some_and(|c| !c.is_empty() && c != context)
        {
            earlier = Some(path.clone());
        }
    }
    Err(SyncError::NotFound(context.to_owned()))
}

/// `name` as a YAML scalar: plain when that cannot be misread, else quoted.
fn scalar(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@/-".contains(c))
        && !["true", "false", "null", "yes", "no", "on", "off"]
            .contains(&name.to_ascii_lowercase().as_str());
    if plain {
        name.to_owned()
    } else {
        Value::from(name).to_string()
    }
}

fn edit(text: &str, context: &str) -> Option<String> {
    const KEY: &str = "current-context";
    if text.trim_start().starts_with('{') {
        // JSON: replace the string value, or add the key first.
        let quoted = Value::from(context).to_string();
        let Some(at) = text.find(&format!("\"{KEY}\"")) else {
            let brace = text.find('{')? + 1;
            let (head, tail) = text.split_at(brace);
            return Some(format!("{head}\"{KEY}\": {quoted},{tail}"));
        };
        let after = at + KEY.len() + 2;
        let open = after + text[after..].find('"')?;
        let mut escaped = false;
        let close = text[open + 1..].char_indices().find_map(|(i, c)| {
            let end = !escaped && c == '"';
            escaped = !escaped && c == '\\';
            end.then_some(open + 1 + i)
        })?;
        return Some(format!("{}{quoted}{}", &text[..open], &text[close + 1..]));
    }
    let value = scalar(context);
    let mut out = String::with_capacity(text.len() + value.len() + 20);
    let mut found = false;
    for line in text.split_inclusive('\n') {
        match line.strip_prefix(KEY).and_then(|r| r.strip_prefix(':')) {
            Some(rest) if !found => {
                found = true;
                let ending = &line[line.trim_end_matches(['\r', '\n']).len()..];
                let comment = rest.find(" #").map_or("", |i| rest[i..].trim_end());
                let _ = write!(out, "{KEY}: {value}{comment}{ending}");
            }
            _ => out.push_str(line),
        }
    }
    if !found {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        let _ = writeln!(out, "{KEY}: {value}");
    }
    Some(out)
}

/// Removes the lock file when dropped.
struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A lock is held for one read and write; one this old was left by a process
/// that was killed. `kubectl`'s lock holds nothing that says whose it is.
const STALE_LOCK: Duration = Duration::from_mins(1);

fn take_lock(lock: &Path) -> std::io::Result<()> {
    let create = || {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock)
            .map(drop)
    };
    let held = match create() {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => e,
        done => return done,
    };
    let age = std::fs::symlink_metadata(lock).and_then(|m| m.modified());
    if age.is_ok_and(|at| at.elapsed().is_ok_and(|a| a > STALE_LOCK)) {
        std::fs::remove_file(lock)?;
        return create();
    }
    Err(held)
}

fn rewrite(path: &Path, context: &str) -> Result<(), SyncError> {
    let io = |e| SyncError::Io(path.to_owned(), e);
    // Write through a symlink rather than replacing it.
    let real = std::fs::canonicalize(path).map_err(io)?;
    let mut lock = real.clone().into_os_string();
    lock.push(".lock");
    let lock = PathBuf::from(lock);
    take_lock(&lock).map_err(|e| SyncError::Io(lock.clone(), e))?;
    let _lock = Lock(lock);

    let text = std::fs::read_to_string(&real).map_err(io)?;
    let unsupported = || SyncError::Unsupported(path.to_owned());
    let mut before = parse(&text).ok_or_else(unsupported)?;
    if before["current-context"] == context {
        return Ok(());
    }
    let new = edit(&text, context).ok_or_else(unsupported)?;
    let after = parse(&new).ok_or_else(unsupported)?;
    before
        .as_object_mut()
        .ok_or_else(unsupported)?
        .insert("current-context".into(), context.into());
    if after != before {
        return Err(unsupported());
    }

    std::fs::metadata(&real)
        .and_then(|m| write_atomic(&real, new.as_bytes(), Some(m.permissions())))
        .map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "# mine\napiVersion: v1\nkind: Config\ncurrent-context: a # keep\n\
        contexts:\n- name: a\n  context: {cluster: c}\n- name: 'true'\n  context: {cluster: c}\n\
        users:\n- name: u\n  user: {token: secret}\n";

    fn file(dir: &Path, name: &str, text: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, text).expect("write");
        p
    }

    /// SEC-12: a lock left by a killed process does not block for good.
    #[test]
    fn a_stale_lock_is_broken_and_a_fresh_one_is_not() {
        let d = tempfile::tempdir().expect("tempdir");
        let p = file(d.path(), "config", CONFIG);
        let lock = file(d.path(), "config.lock", "");
        assert!(rewrite(&p, "true").is_err(), "someone is writing");
        std::fs::File::options()
            .write(true)
            .open(&lock)
            .and_then(|f| f.set_modified(std::time::SystemTime::now() - 2 * STALE_LOCK))
            .expect("age the lock");
        rewrite(&p, "true").expect("stale lock");
        assert!(!lock.exists());
    }

    #[test]
    fn only_the_current_context_line_changes() {
        let d = tempfile::tempdir().expect("tempdir");
        let p = file(d.path(), "config", CONFIG);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        }
        let done = set_current_context(std::slice::from_ref(&p), "true").expect("sync");
        assert_eq!(done.shadowed_by, None);
        let text = std::fs::read_to_string(&p).expect("read");
        assert_eq!(
            text,
            CONFIG.replace(
                "current-context: a # keep",
                "current-context: \"true\" # keep"
            )
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&p).expect("stat").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(std::fs::read_dir(d.path()).expect("dir").count(), 1);
    }

    #[test]
    fn writes_the_defining_file_and_reports_shadowing() {
        let d = tempfile::tempdir().expect("tempdir");
        let first = file(
            d.path(),
            "one",
            "current-context: x\ncontexts:\n- name: x\n",
        );
        let second = file(d.path(), "two", "contexts:\n- name: b\n");
        let done = set_current_context(&[first.clone(), second.clone()], "b").expect("sync");
        assert_eq!(done.path, second);
        assert_eq!(done.shadowed_by, Some(first));
        assert!(
            std::fs::read_to_string(&second)
                .expect("read")
                .ends_with("current-context: b\n")
        );
    }

    #[test]
    fn json_is_edited_in_place_and_a_lock_is_respected() {
        let d = tempfile::tempdir().expect("tempdir");
        let text =
            "{\"current-context\": \"a\", \"contexts\": [{\"name\": \"a\"}, {\"name\": \"b\"}]}";
        let p = file(d.path(), "config", text);
        let lock = file(d.path(), "config.lock", "");
        assert!(set_current_context(std::slice::from_ref(&p), "b").is_err());
        assert_eq!(std::fs::read_to_string(&p).expect("read"), text);
        std::fs::remove_file(lock).expect("unlock");
        set_current_context(std::slice::from_ref(&p), "b").expect("sync");
        assert_eq!(
            std::fs::read_to_string(&p).expect("read"),
            text.replacen("\"a\"", "\"b\"", 1)
        );
    }
}
