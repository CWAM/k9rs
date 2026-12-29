//! What the header and the command line are told: context, RBAC badge and
//! completions.

use k9rs_core::{Action, Gvr, Scope};
use k9rs_tui::chrome::{HeaderInfo, Rbac};

use super::AppController;
use crate::command;
use crate::msg::UiCmd;
use crate::multi::Namespaces;

impl AppController {
    fn header(&self) -> HeaderInfo {
        match &self.live {
            Some(l) => HeaderInfo {
                context: l.context.clone(),
                cluster: l.cluster.clone(),
                k8s_version: l
                    .session
                    .server_version()
                    .map(|v| v.git_version.clone())
                    .unwrap_or_default(),
                namespace: self.ns_label(),
                rbac: Rbac::Unknown,
                favorites: self.favorites.keys(),
                read_only: self.state.read_only,
            },
            None => HeaderInfo::default(),
        }
    }

    pub(super) fn send_header(&self, rbac: Rbac) {
        let mut h = self.header();
        h.rbac = rbac;
        self.ui(UiCmd::Header(h));
    }

    /// Check `list` on the top table's resource in the background and update the
    /// badge. Several namespaces are asked about one by one.
    pub(super) fn check_rbac(&self, gvr: &Gvr, listed: &Namespaces) {
        let Some(l) = &self.live else { return };
        let access = l.access.clone();
        let (gvr, scopes) = (gvr.clone(), listed.scopes());
        let (ui, actions) = (self.ui.clone(), self.actions.clone());
        tokio::spawn(async move {
            let mut ok = true;
            for scope in &scopes {
                let ns = match scope {
                    Scope::Namespace(n) => Some(n.as_str()),
                    _ => None,
                };
                ok &= access.can_i("list", &gvr, ns).await;
            }
            let _ = ui.send(UiCmd::Rbac(if ok { Rbac::Allowed } else { Rbac::Denied }));
            let _ = actions.send(Action::Render);
        });
    }

    pub(super) fn send_completions(&self) {
        let Some(l) = &self.live else { return };
        let mut words: Vec<String> = l
            .discovery
            .iter()
            .flat_map(|(g, i)| {
                std::iter::once(g.resource.clone()).chain(i.short_names.iter().cloned())
            })
            .chain(self.cfg.aliases.keys().cloned())
            .chain(
                command::COMMANDS
                    .iter()
                    .filter(|c| c.everywhere)
                    .map(|c| c.name().to_owned()),
            )
            .chain(self.view_names())
            .collect();
        words.sort();
        words.dedup();
        self.ui(UiCmd::Completions(words));
    }
}
