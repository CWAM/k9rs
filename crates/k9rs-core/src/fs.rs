//! The file-system helpers that crates which cannot see each other share: home
//! expansion, atomic replacement and files only the user may read.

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

/// Create `dir` and its missing parents, the new ones for the user only.
///
/// # Errors
/// Any I/O error.
pub fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Like [`write_atomic`] for a file that only the user may read, whatever was
/// there before. A symlink at `path` is followed, so a linked state file stays
/// a link.
///
/// # Errors
/// As [`write_atomic`].
pub fn write_atomic_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut real = path.to_owned();
    // `canonicalize` would fail for a link whose target does not exist yet.
    for _ in 0..8 {
        let Ok(to) = std::fs::read_link(&real) else {
            break;
        };
        real = real.parent().unwrap_or_else(|| Path::new("")).join(to);
    }
    #[cfg(unix)]
    let private = Some(std::os::unix::fs::PermissionsExt::from_mode(0o600));
    #[cfg(not(unix))]
    let private = None;
    write_atomic(&real, contents, private)
}

/// Create the new file `path`, readable by the user only, with all of
/// `contents` or not at all. Nothing that is already there, symlinks included,
/// is opened or replaced. Missing parent directories are created private.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`] if something is at `path`; else any I/O
/// error.
pub fn write_new_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir_all(parent)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.part", std::process::id()));
    let part = path.with_file_name(name);
    write_atomic_private(&part, contents)?;
    // A hard link, unlike a rename, never replaces what is there.
    let linked = std::fs::hard_link(&part, path);
    let _ = std::fs::remove_file(&part);
    match linked {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            // A file system without hard links.
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(path)?.write_all(contents)
        }
        done => done,
    }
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

    #[cfg(unix)]
    #[test]
    fn private_writes_are_private_and_respect_what_is_there() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("k9rs-core-private-{}", std::process::id()));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

        let new = dir.join("dumps/a.log");
        write_new_private(&new, b"one").unwrap();
        assert_eq!(mode(&new), 0o600);
        assert_eq!(mode(&dir.join("dumps")), 0o700);
        let again = write_new_private(&new, b"two").unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        let trap = dir.join("dumps/b.log");
        symlink(dir.join("victim"), &trap).unwrap();
        assert!(write_new_private(&trap, b"x").is_err());
        assert!(!dir.join("victim").exists());
        assert_eq!(std::fs::read(&new).unwrap(), b"one");
        assert_eq!(std::fs::read_dir(dir.join("dumps")).unwrap().count(), 2);

        // Replacing: a link stays a link and its target becomes private.
        std::fs::write(dir.join("real"), "old").unwrap();
        std::fs::set_permissions(dir.join("real"), PermissionsExt::from_mode(0o644)).unwrap();
        symlink("real", dir.join("link")).unwrap();
        write_atomic_private(&dir.join("link"), b"new").unwrap();
        assert!(
            std::fs::symlink_metadata(dir.join("link"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(std::fs::read(dir.join("real")).unwrap(), b"new");
        assert_eq!(mode(&dir.join("real")), 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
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
