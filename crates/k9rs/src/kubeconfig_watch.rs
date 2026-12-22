//! Watch the kubeconfig files and say when they changed (debounced).
//!
//! The directories are watched, not the files, because tools replace a
//! kubeconfig by renaming a new one over it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

/// Quiet period after the last change before it is reported.
pub const DEBOUNCE: Duration = Duration::from_millis(400);

/// Stops watching when dropped.
pub struct KubeconfigWatcher {
    _watcher: RecommendedWatcher,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for KubeconfigWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The part of `path` before the first glob metacharacter.
fn fixed_prefix(path: &Path) -> PathBuf {
    path.components()
        .take_while(|c| !c.as_os_str().to_string_lossy().contains(['*', '?', '[']))
        .collect()
}

/// The directories that hold `inputs` (paths or globs) and, for symlinks, their
/// targets.
fn directories(inputs: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    for input in inputs {
        let fixed = fixed_prefix(input);
        let dir = if fixed == *input {
            input.parent().map(Path::to_path_buf)
        } else {
            Some(fixed)
        };
        out.extend(dir);
        if let Ok(target) = std::fs::canonicalize(input) {
            out.extend(target.parent().map(Path::to_path_buf));
        }
    }
    out.retain(|d| d.is_dir());
    out
}

/// Call `changed` after files next to `inputs` were written, renamed or removed.
/// Other files in those directories trigger it too: the caller compares.
///
/// # Errors
/// The platform watcher cannot be created.
pub fn watch(
    inputs: &[PathBuf],
    debounce: Duration,
    changed: impl Fn() -> bool + Send + 'static,
) -> notify::Result<KubeconfigWatcher> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // Reading a file must not count, or reloading would trigger itself.
        if event.is_ok_and(|e| !matches!(e.kind, EventKind::Access(_))) {
            let _ = tx.send(());
        }
    })?;
    for dir in directories(inputs) {
        if let Err(e) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
            tracing::warn!(dir = %dir.display(), error = %e, "cannot watch for kubeconfig changes");
        }
    }
    let task = tokio::spawn(async move {
        while rx.recv().await.is_some() {
            while let Ok(Some(())) = tokio::time::timeout(debounce, rx.recv()).await {}
            if !changed() {
                return;
            }
        }
    });
    Ok(KubeconfigWatcher {
        _watcher: watcher,
        task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_watch_their_fixed_directory() {
        assert_eq!(
            fixed_prefix(Path::new("/a/b/*.yaml")),
            PathBuf::from("/a/b")
        );
    }

    #[tokio::test]
    async fn a_burst_of_writes_is_reported_once_and_reads_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config");
        std::fs::write(&file, "a").unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _w = watch(
            std::slice::from_ref(&file),
            Duration::from_millis(200),
            move || tx.send(()).is_ok(),
        )
        .unwrap();
        for text in ["b", "c"] {
            let tmp = dir.path().join("tmp");
            std::fs::write(&tmp, text).unwrap();
            std::fs::rename(&tmp, &file).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        std::fs::read_to_string(&file).unwrap();
        let more = tokio::time::timeout(Duration::from_millis(600), rx.recv()).await;
        assert!(more.is_err(), "reported twice");
    }
}
