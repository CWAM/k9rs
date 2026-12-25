//! A pretend container filesystem behind `exec` of `tar`, `test -d`, `mkdir`,
//! `mv`, `cp` and `rm`.
//!
//! Regular files and symlinks are stored; a directory exists when something is
//! below it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Files of all containers, keyed by `(namespace/pod/container, absolute path)`.
#[derive(Debug, Default)]
pub(crate) struct Fs {
    files: BTreeMap<(String, String), Node>,
    pub(crate) without_tar: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum Node {
    File(Vec<u8>),
    Link(String),
}

pub(crate) type SharedFs = Arc<Mutex<Fs>>;

pub(crate) fn lock(fs: &SharedFs) -> MutexGuard<'_, Fs> {
    fs.lock().unwrap_or_else(PoisonError::into_inner)
}

fn join(dir: &str, name: &str) -> String {
    let name = name.trim_start_matches("./").trim_end_matches('/');
    format!("{}/{name}", dir.trim_end_matches('/'))
}

impl Fs {
    pub(crate) fn put(&mut self, container: &str, path: &str, data: Vec<u8>) {
        self.set(container, path, Node::File(data));
    }

    pub(crate) fn link(&mut self, container: &str, path: &str, to: &str) {
        self.set(container, path, Node::Link(to.into()));
    }

    fn set(&mut self, container: &str, path: &str, node: Node) {
        self.files.insert((container.into(), path.into()), node);
    }

    pub(crate) fn link_target(&self, container: &str, path: &str) -> Option<String> {
        match self.files.get(&(container.into(), path.into()))? {
            Node::Link(to) => Some(to.clone()),
            Node::File(_) => None,
        }
    }

    pub(crate) fn get(&self, container: &str, path: &str) -> Option<Vec<u8>> {
        match self.files.get(&(container.into(), path.into()))? {
            Node::File(data) => Some(data.clone()),
            Node::Link(_) => None,
        }
    }

    pub(crate) fn is_dir(&self, container: &str, path: &str) -> bool {
        let prefix = format!("{}/", path.trim_end_matches('/'));
        path == "/"
            || path == "/tmp"
            || self
                .files
                .keys()
                .any(|(c, p)| c == container && p.starts_with(&prefix))
    }

    /// `rm -rf path`.
    pub(crate) fn remove(&mut self, container: &str, path: &str) {
        let below = format!("{}/", path.trim_end_matches('/'));
        self.files
            .retain(|(c, p), _| c != container || (p != path && !p.starts_with(&below)));
    }

    /// `mv from to`, or with `keep` `cp -Rp from/. to`. `false` if there is no
    /// `from`.
    pub(crate) fn transfer(&mut self, container: &str, from: &str, to: &str, keep: bool) -> bool {
        let below = format!("{from}/");
        let moved: Vec<(String, Node)> = self
            .files
            .iter()
            .filter(|((c, p), _)| c == container && (p == from || p.starts_with(&below)))
            .map(|((_, p), data)| (p.clone(), data.clone()))
            .collect();
        for (path, data) in &moved {
            if !keep {
                self.files.remove(&(container.into(), path.clone()));
            }
            self.set(
                container,
                &format!("{to}{}", &path[from.len()..]),
                data.clone(),
            );
        }
        !moved.is_empty()
    }

    /// Paths of the files of `container`.
    pub(crate) fn paths(&self, container: &str) -> Vec<String> {
        self.files
            .keys()
            .filter(|(c, _)| c == container)
            .map(|(_, p)| p.clone())
            .collect()
    }

    /// `tar cf - -C dir name`.
    pub(crate) fn archive(
        &self,
        container: &str,
        dir: &str,
        name: &str,
    ) -> Result<Vec<u8>, String> {
        let root = join(dir, name);
        let below = format!("{root}/");
        let name = name.trim_start_matches("./");
        let mut tar = tar::Builder::new(Vec::new());
        let mut found = false;
        for ((c, path), data) in &self.files {
            let entry = if *path == root {
                name.to_owned()
            } else if let Some(rest) = path.strip_prefix(&below) {
                format!("{name}/{rest}")
            } else {
                continue;
            };
            if c != container {
                continue;
            }
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            match data {
                Node::File(data) => {
                    header.set_size(data.len() as u64);
                    tar.append_data(&mut header, entry, data.as_slice())
                }
                Node::Link(to) => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_size(0);
                    tar.append_link(&mut header, entry, to)
                }
            }
            .map_err(|e| e.to_string())?;
            found = true;
        }
        if !found {
            return Err(format!(
                "tar: {name}: Cannot stat: No such file or directory"
            ));
        }
        tar.into_inner().map_err(|e| e.to_string())
    }

    /// `tar xf - -C dir`.
    pub(crate) fn unpack(&mut self, container: &str, dir: &str, data: &[u8]) -> Result<(), String> {
        let mut archive = tar::Archive::new(data);
        for entry in archive.entries().map_err(|e| format!("tar: {e}"))? {
            let mut entry = entry.map_err(|e| format!("tar: {e}"))?;
            let kind = entry.header().entry_type();
            if !(kind.is_file() || kind.is_symlink()) {
                continue;
            }
            let path = entry.path().map_err(|e| format!("tar: {e}"))?;
            let path = join(dir, &path.to_string_lossy());
            if kind.is_symlink() {
                let to = entry.link_name().map_err(|e| format!("tar: {e}"))?;
                let to = to.map(|t| t.to_string_lossy().into_owned());
                self.link(container, &path, &to.unwrap_or_default());
                continue;
            }
            let mut body = Vec::new();
            let read = entry.read_to_end(&mut body);
            // A truncated entry leaves a partial file, as with real `tar`.
            self.put(container, &path, body);
            read.map_err(|e| format!("tar: {e}"))?;
        }
        Ok(())
    }
}
