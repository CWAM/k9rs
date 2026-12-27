//! `r` in `:ctx`, k9s' *rename*: the one action that writes the user's
//! kubeconfig. The editing is [`k9rs_config::kubectl::rename`]; here are the dialogs and
//! what k9rs keeps under a context's name, which moves along (its directory
//! holds `readOnly`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use k9rs_config::kubectl::rename;
use k9rs_config::paths::context_dir;
use k9rs_config::state::StateFile;
use k9rs_kube::Kubeconfigs;
use k9rs_tui::{ConfirmDialog, FieldKind, FieldSpec, InputDialog};

use super::AppController;
use crate::actions::Io;

/// What one rename needs.
struct Rename {
    kubeconfigs: Arc<Kubeconfigs>,
    old: String,
    cluster: String,
    config_dir: Option<PathBuf>,
    state_path: Option<PathBuf>,
    read_only: bool,
}

/// `<from> → <to>` of the settings directory, when there is one to move.
type Move = Option<(PathBuf, PathBuf)>;

impl Rename {
    fn settings(&self, new: &str) -> Result<Move, String> {
        let Some(dir) = &self.config_dir else {
            return Ok(None);
        };
        let from = context_dir(dir, &self.cluster, &self.old);
        let to = context_dir(dir, &self.cluster, new);
        if from == to || !from.exists() {
            return Ok(None);
        }
        if to.exists() {
            return Err(format!(
                "{} holds settings already; move or delete it first",
                to.display()
            ));
        }
        Ok(Some((from, to)))
    }

    /// Ask, confirm and write. The new name, if the context was renamed.
    async fn run(self, io: &Io) -> Option<String> {
        let form = InputDialog::new(
            format!("Rename context {}", self.old),
            vec![FieldSpec::new("name", "New name", FieldKind::Text).default_value(&self.old)],
        );
        let new = io.ask(form).await?.field("name")?.trim().to_owned();
        if new == self.old {
            return None;
        }
        let planned = rename::plan(self.kubeconfigs.sources(), &self.old, &new)
            .map_err(|e| e.to_string())
            .and_then(|plan| Ok((plan, self.settings(&new)?)));
        let (plan, settings) = match planned {
            Ok(p) => p,
            Err(e) => {
                io.error(format!("cannot rename {}: {e}", self.old));
                return None;
            }
        };
        let mut lines = vec![format!("Rename {} to {new} by writing:", self.old)];
        for file in plan.files() {
            lines.push(format!("  {}", file.display()));
        }
        lines.push("The old contents are kept beside it, in <file>.bak".to_owned());
        for file in plan.shadowed() {
            lines.push(format!(
                "{} also defines {}: that one will show up",
                file.display(),
                self.old
            ));
        }
        if settings.is_some() {
            lines.push("The context's k9rs settings move with it".to_owned());
        }
        io.ask(ConfirmDialog::new("Write the kubeconfig", lines))
            .await?;
        if !io.writable(self.read_only, "renaming a context") {
            return None;
        }
        if let Err(e) = plan.apply() {
            io.error(format!("cannot rename {}: {e}", self.old));
            return None;
        }
        if let Err(e) = self.carry_over(&new, settings) {
            io.error(format!("renamed to {new}, but {e}"));
        } else {
            io.status(format!("renamed {} to {new}", self.old));
        }
        Some(new)
    }

    /// Move the settings directory, saved state and pin to the new name.
    fn carry_over(&self, new: &str, settings: Move) -> Result<(), String> {
        if let Some((from, to)) = settings {
            std::fs::rename(&from, &to)
                .map_err(|e| format!("{} was not moved: {e}", from.display()))?;
        }
        let Some(path) = self.state_path.as_deref().filter(|p| Path::exists(p)) else {
            return Ok(());
        };
        let key = |context: &str| format!("{}/{context}", self.cluster);
        StateFile::update(path, |st| {
            if let Some(kept) = st.contexts.remove(&key(&self.old)) {
                st.contexts.insert(key(new), kept);
            }
            for pinned in &mut st.pinned_contexts {
                if *pinned == self.old {
                    new.clone_into(pinned);
                }
            }
        })
        .map_err(|e| format!("the saved state was not moved: {e}"))
    }
}

impl AppController {
    /// Ask for a new name of the context `old` and give it that.
    pub(super) fn rename_context(&mut self, old: String) {
        if self.state.read_only {
            return self.err("read-only mode: renaming a context is disabled");
        }
        let Some(info) = self.cfg.kubeconfigs.context(&old) else {
            return self.err(format!("context {old:?} not found"));
        };
        let rename = Rename {
            kubeconfigs: self.cfg.kubeconfigs.clone(),
            old: old.clone(),
            cluster: info.cluster,
            config_dir: self.cfg.config_dir.clone(),
            state_path: self.cfg.state_path.clone(),
            read_only: self.state.read_only,
        };
        let (io, _) = self.svc.flow_holding_keys();
        self.fetch(
            async move {
                let new = rename.run(&io).await;
                io.idle();
                new
            },
            move |c, new| {
                Box::pin(async move {
                    if let Some(new) = new {
                        c.renamed(&old, &new).await;
                    }
                })
            },
        );
    }

    /// The kubeconfig now calls `old` `new`.
    async fn renamed(&mut self, old: &str, new: &str) {
        match self.cfg.kubeconfigs.reload() {
            Ok(k) => self.cfg.kubeconfigs = Arc::new(k),
            Err(e) => return self.err(format!("cannot read the kubeconfig again: {e}")),
        }
        if self.cfg.context.as_deref() == Some(old) {
            self.cfg.context = Some(new.to_owned());
        }
        // The session in use, or being made, goes by the old name: connect
        // under the new one.
        let connecting = self.connecting.as_ref().and_then(|a| a.context.as_deref());
        if self.live.as_ref().is_some_and(|l| l.context == old) || connecting == Some(old) {
            self.switch_context(new, None);
            if let Some(arrival) = &mut self.connecting {
                arrival.note = Some(format!("renamed {old} to {new}"));
            }
        } else {
            self.replace_top();
            self.push_contexts();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_state_and_pin_follow_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.yaml");
        StateFile::update(&state, |st| {
            st.contexts.entry("c/old".into()).or_default().namespace = "n".into();
            st.pinned_contexts = vec!["other".into(), "old".into()];
        })
        .unwrap();
        let old = context_dir(dir.path(), "c", "old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("config.yaml"), "k9s: {readOnly: true}\n").unwrap();
        let rename = Rename {
            kubeconfigs: Arc::default(),
            old: "old".into(),
            cluster: "c".into(),
            config_dir: Some(dir.path().to_owned()),
            state_path: Some(state.clone()),
            read_only: false,
        };
        let settings = rename.settings("new").unwrap();
        rename.carry_over("new", settings).unwrap();
        let new = context_dir(dir.path(), "c", "new");
        assert!(new.join("config.yaml").exists() && !old.exists());
        let st = StateFile::load(&state).unwrap();
        assert_eq!(st.pinned_contexts, ["other", "new"]);
        assert_eq!(st.contexts.keys().collect::<Vec<_>>(), ["c/new"]);
        // Settings already under the new name are not written over.
        std::fs::create_dir_all(&old).unwrap();
        assert!(rename.settings("new").unwrap_err().contains("already"));
    }
}
