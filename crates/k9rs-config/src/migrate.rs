//! One-time moves of files written by earlier k9rs builds (ADR-0011):
//!
//! - `<state dir>/favorites.yaml` and `port_forwards.yaml` go into `state.yaml`;
//! - `<config dir>/contexts/…/config.yaml` goes to `clusters/…`.
//!
//! An old file is removed only once its contents are safely in the new place.
//! Nothing here fails: every outcome is described in the returned messages,
//! which the binary logs.

use std::collections::BTreeMap;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::parse::load_file;
use crate::paths::context_config_path;
use crate::state::{STATE_FILE, SavedForwardConfig, StateFile};

/// Old favourites file, in the state dir.
const FAVORITES: &str = "favorites.yaml";
/// Old saved forwards file, in the state dir.
const FORWARDS: &str = "port_forwards.yaml";
/// Old per-context directory, in the config dir.
const CONTEXTS: &str = "contexts";

/// Run every migration. Does nothing when there are no old files.
pub fn migrate_legacy(config_dir: Option<&Path>, state_dir: Option<&Path>) -> Vec<String> {
    let mut log = Vec::new();
    if let Some(dir) = state_dir {
        migrate_state(dir, &mut log);
    }
    if let Some(dir) = config_dir {
        migrate_contexts(dir, &mut log);
    }
    log
}

/// `cluster/context` → list, as both old files were laid out.
fn read_old<T: DeserializeOwned + Default>(path: &Path, log: &mut Vec<String>) -> Option<T> {
    if !path.exists() {
        return None;
    }
    match load_file::<T>(path) {
        Ok(l) => Some(l.value),
        Err(e) => {
            log.push(format!("kept {}: {}", path.display(), e.summary()));
            None
        }
    }
}

fn migrate_state(dir: &Path, log: &mut Vec<String>) {
    let fav_path = dir.join(FAVORITES);
    let pf_path = dir.join(FORWARDS);
    let favorites = read_old::<BTreeMap<String, Vec<String>>>(&fav_path, log);
    let forwards = read_old::<BTreeMap<String, Vec<SavedForwardConfig>>>(&pf_path, log);
    let done: Vec<&Path> = [
        favorites.as_ref().map(|_| fav_path.as_path()),
        forwards.as_ref().map(|_| pf_path.as_path()),
    ]
    .into_iter()
    .flatten()
    .collect();
    if done.is_empty() {
        return;
    }
    let state_path = dir.join(STATE_FILE);
    let written = StateFile::update(&state_path, |state| {
        for (key, list) in favorites.unwrap_or_default() {
            let have = &mut state.contexts.entry(key).or_default().favorites;
            for ns in list {
                if !have.contains(&ns) {
                    have.push(ns);
                }
            }
        }
        for (key, list) in forwards.unwrap_or_default() {
            let have = &mut state.contexts.entry(key).or_default().port_forwards;
            for f in list {
                if !have.contains(&f) {
                    have.push(f);
                }
            }
        }
    });
    if let Err(e) = written {
        log.push(format!("old state files kept: {e}"));
        return;
    }
    for old in done {
        match std::fs::remove_file(old) {
            Ok(()) => log.push(format!(
                "moved {} into {}",
                old.display(),
                state_path.display()
            )),
            Err(e) => log.push(format!("cannot remove {}: {e}", old.display())),
        }
    }
}

fn subdirs(dir: &Path) -> Vec<(String, std::path::PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect()
}

fn migrate_contexts(config_dir: &Path, log: &mut Vec<String>) {
    let root = config_dir.join(CONTEXTS);
    for (cluster, cluster_dir) in subdirs(&root) {
        for (context, context_dir) in subdirs(&cluster_dir) {
            let old = context_dir.join(crate::k9rs::CONFIG_FILE);
            if !old.is_file() {
                continue;
            }
            let new = context_config_path(config_dir, &cluster, &context);
            if new.exists() {
                log.push(format!(
                    "ignoring {}: {} exists",
                    old.display(),
                    new.display()
                ));
                continue;
            }
            let moved = new
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::rename(&old, &new));
            match moved {
                Ok(()) => log.push(format!("moved {} to {}", old.display(), new.display())),
                Err(e) => log.push(format!("cannot move {}: {e}", old.display())),
            }
            // Only succeeds on an empty directory.
            let _ = std::fs::remove_dir(&context_dir);
        }
        let _ = std::fs::remove_dir(&cluster_dir);
    }
    let _ = std::fs::remove_dir(&root);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn old_state_files_move_into_state_yaml() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        write(
            &dir.join(STATE_FILE),
            "future: 1\ncontexts:\n  c/x:\n    namespace: demo\n    other: keep\n",
        );
        write(&dir.join(FAVORITES), "c/x: [demo, default]\nc/y: [a]\n");
        write(
            &dir.join(FORWARDS),
            "c/x:\n- {kind: pod, namespace: demo, name: web, container_port: 80, local_address: localhost, local_port: 8080}\n",
        );
        let log = migrate_legacy(None, Some(dir));
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(!dir.join(FAVORITES).exists() && !dir.join(FORWARDS).exists());
        let s = StateFile::load(&dir.join(STATE_FILE)).unwrap();
        let x = &s.contexts["c/x"];
        assert_eq!(x.namespace, "demo");
        assert_eq!(x.favorites, ["demo", "default"]);
        assert_eq!(x.port_forwards[0].local_port, 8080);
        assert_eq!(x.extra["other"], "keep");
        assert_eq!(s.extra["future"], 1);
        assert_eq!(s.contexts["c/y"].favorites, ["a"]);
        // Once only.
        let moved = migrate_legacy(None, Some(dir));
        assert!(moved.is_empty(), "{moved:?}");
    }

    #[test]
    fn nothing_is_removed_when_it_cannot_be_moved() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        write(&dir.join(FAVORITES), "c/x: [demo]\n");
        write(&dir.join(FORWARDS), "c/x: [oops\n");
        write(&dir.join(STATE_FILE), "contexts: [bad\n");
        let log = migrate_legacy(None, Some(dir));
        assert!(!log.is_empty(), "the migration logged nothing");
        assert!(dir.join(FAVORITES).exists() && dir.join(FORWARDS).exists());
    }

    #[test]
    fn imported_context_configs_move_to_the_k9s_layout() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        write(&dir.join("contexts/c/x/config.yaml"), "old-x");
        write(&dir.join("contexts/c/y/config.yaml"), "old-y");
        write(&context_config_path(dir, "c", "y"), "new-y");
        migrate_legacy(Some(dir), None);
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(&context_config_path(dir, "c", "x")), "old-x");
        assert_eq!(read(&context_config_path(dir, "c", "y")), "new-y");
        assert!(!dir.join("contexts/c/x").exists());
        assert!(dir.join("contexts/c/y/config.yaml").exists());
    }
}
