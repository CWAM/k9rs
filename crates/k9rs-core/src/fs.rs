//! The file-system helpers that `k9rs-config` and `k9rs-kube`, which cannot
//! see each other, both need.

use std::fs::{OpenOptions, Permissions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The user's home directory (`$HOME`; the profile directory on Windows), if
/// there is one. The one lookup of it.
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|h| !h.as_os_str().is_empty())
}

/// Expand a leading `~` or `~/` to `home`. Anything else, and everything when
/// `home` is unknown, is returned as written. A trailing `/` is kept.
#[must_use]
pub fn expand_home(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix('~'), home) {
        (Some(""), Some(h)) => h.to_path_buf(),
        (Some(rest), Some(h)) if rest.starts_with('/') => {
            let mut out = h.as_os_str().to_owned();
            out.push(rest);
            out.into()
        }
        _ => PathBuf::from(path),
    }
}

/// Replace `path` with `contents`: write a new file beside it, then rename it
/// over the old one, so a reader never sees half a file. Missing parent
/// directories are created. With `permissions` the new file is private while it
/// is written and then gets exactly those; without, the process default applies.
///
/// # Errors
/// Any I/O error; `path` is then unchanged and no temporary file is left.
pub fn write_atomic(
    path: &Path,
    contents: &[u8],
    permissions: Option<Permissions>,
) -> io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(name);
    let written = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if permissions.is_some() {
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(contents)?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_expansion() {
        let h = Some(Path::new("/h"));
        assert_eq!(expand_home("~", h), PathBuf::from("/h"));
        assert_eq!(expand_home("~/a/", h).as_os_str(), "/h/a/");
        assert_eq!(expand_home("~other/a", h), PathBuf::from("~other/a"));
        assert_eq!(expand_home("~/a", None), PathBuf::from("~/a"));
    }

    #[test]
    fn write_atomic_replaces_and_leaves_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("k9rs-core-fs-{}", std::process::id()));
        let path = dir.join("sub/state.yaml");
        write_atomic(&path, b"one", None).unwrap();
        write_atomic(&path, b"two", None).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        // Renaming a file over a directory fails and must clean up.
        assert!(write_atomic(&dir.join("sub"), b"x", None).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
