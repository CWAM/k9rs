//! Keys on the selected row that the view passed back.

use k9rs_core::{Action, Gvr, Key, KeyCode};
use k9rs_tui::{Component, Selection};

use super::Root;
use super::views::Kind;
use crate::keys::Press;
use crate::msg::{CtlMsg, Intent};
use crate::multi;

impl Root {
    /// A key the top view did not bind.
    pub(super) fn unhandled_key(&mut self, k: Key) -> Vec<Action> {
        let kind = self.top().map(|v| v.kind);
        if !matches!(kind, Some(Kind::Table | Kind::Tree)) {
            return Vec::new();
        }
        let press = self
            .press
            .clone()
            .filter(|p| p.key == k)
            .unwrap_or_else(|| Press::plain(k));
        let selection = self.shell.selection().unwrap_or_default();
        let overridden = press.plugins && self.overridden(k, &selection);
        let plain = !k.ctrl && !k.alt && !overridden;
        let intent = match k.code {
            KeyCode::Char('y') if plain && press.allows("yaml") => Some(Intent::Yaml),
            KeyCode::Char('d') if plain && press.allows("describe") => Some(Intent::Describe),
            KeyCode::Char('l') if plain && press.allows("logs") => Some(Intent::Logs),
            KeyCode::Char('p') if plain && press.allows("logs_previous") => {
                Some(Intent::PreviousLogs)
            }
            KeyCode::Char('x') if plain && press.allows("decode") => Some(Intent::Decode),
            KeyCode::Char('E') if plain && press.allows("table.events") => Some(Intent::Events),
            KeyCode::Char('Y') if plain && press.allows("table.why") => Some(Intent::Why),
            KeyCode::Char('T') if plain && press.allows("table.timeline") => Some(Intent::Timeline),
            KeyCode::Char('c')
                if plain
                    && press.allows("table.copy")
                    && !(self.cordons(&selection) && press.allows("cordon")) =>
            {
                return self.copy_name(&selection);
            }
            KeyCode::Char('n') if plain && press.allows("table.copy_namespace") => {
                match self.row_namespace(&selection, "table.copy_namespace") {
                    Some(ns) => return self.copy(&format!("namespace {ns:?}"), &ns),
                    None => None,
                }
            }
            KeyCode::Char('w') if plain && press.allows("table.warp") => {
                if let Some(namespace) = self.row_namespace(&selection, "table.warp") {
                    self.snapshot();
                    self.send_on_view(CtlMsg::Warp(namespace));
                    return Vec::new();
                }
                None
            }
            KeyCode::Char(c) if plain => self.related_intent(c, &press, &selection),
            _ => None,
        };
        if k.ctrl && k.code == KeyCode::Char('o') && !overridden && press.allows("table.explain") {
            let row = selection.key.as_ref();
            let row = row.map(|key| multi::row_ref(self.top_gvr(), key));
            self.snapshot();
            self.send_on_view(CtlMsg::Explain(row));
            return Vec::new();
        }
        let msg = match (intent, &selection.key) {
            (Some(intent), Some(key)) => {
                self.snapshot();
                CtlMsg::Select {
                    key: if kind == Some(Kind::Tree) {
                        format!("{}|{key}", key.gvr)
                    } else {
                        multi::row_ref(self.top_gvr(), key)
                    },
                    intent,
                }
            }
            (Some(intent), None) => {
                let what = match intent {
                    Intent::Yaml => "YAML",
                    Intent::Describe => "Describe",
                    Intent::Logs => "Logs",
                    Intent::PreviousLogs => "Previous logs",
                    Intent::Decode => "Decode",
                    Intent::Events => "Events",
                    Intent::Drill => "Open",
                    Intent::Copy => "Copy",
                    Intent::ShowNode => "Show node",
                    Intent::ShowForwards => "Show port-forwards",
                    Intent::JumpOwner => "Jump owner",
                    Intent::ReplicaSets => "ReplicaSets",
                    Intent::UsedBy => "Used by",
                    Intent::Why => "Why",
                    Intent::Timeline => "Timeline",
                };
                return vec![Action::Status(crate::actions::no_row(what))];
            }
            (None, _) => CtlMsg::Key { press, selection },
        };
        self.send_on_view(msg);
        Vec::new()
    }

    /// The k9s keys that lead to a related object. `None` where the row's
    /// kind has no such action, so that a plugin can have the key.
    fn related_intent(&self, key: char, press: &Press, selection: &Selection) -> Option<Intent> {
        let (id, intent) = match key {
            'o' => ("show_node", Intent::ShowNode),
            'f' => ("show_forwards", Intent::ShowForwards),
            'J' => ("jump_owner", Intent::JumpOwner),
            'z' => ("replicasets", Intent::ReplicaSets),
            'u' => ("used_by", Intent::UsedBy),
            _ => return None,
        };
        let view = self.top_gvr()?;
        let row_kind = selection
            .key
            .as_ref()
            .and_then(|k| multi::row_kind(view, k));
        // A tree node knows its own kind; a row of a mixed view says it.
        let resource = match (row_kind, self.top().map(|v| v.kind), &selection.key) {
            (Some(kind), ..) => kind.rsplit('/').next().unwrap_or(kind),
            (None, Some(Kind::Tree), Some(k)) => k.gvr.resource.as_str(),
            _ => view.resource.as_str(),
        };
        (press.allows(id) && self.keys.applies(id, resource)).then_some(intent)
    }

    /// The namespace of the selected row, where `id` works on it.
    fn row_namespace(&self, selection: &Selection, id: &str) -> Option<String> {
        let resource = &self.top_gvr()?.resource;
        let row = selection.key.as_ref()?;
        self.keys
            .applies(id, resource)
            .then(|| row.namespace.clone())
            .flatten()
    }

    /// Does `c` mean *cordon* (not copy) on the selected row?
    fn cordons(&self, selection: &Selection) -> bool {
        let gvr = self.top_gvr();
        // Rows of a mixed view say their own kind.
        let kind = gvr
            .zip(selection.key.as_ref())
            .and_then(|(v, k)| multi::row_kind(v, k));
        !self.read_only
            && kind.map_or_else(
                || gvr.is_some_and(|g| g.resource == "nodes"),
                |k| k == Gvr::nodes().to_string(),
            )
    }

    fn copy_name(&mut self, selection: &Selection) -> Vec<Action> {
        match &selection.key {
            Some(k) => self.copy(&format!("{:?}", k.name), &k.name),
            None => vec![Action::Status(crate::actions::no_row("Copy"))],
        }
    }
}
