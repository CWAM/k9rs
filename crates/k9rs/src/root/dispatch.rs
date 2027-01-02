//! Key dispatch: hotkeys, the prompt and the keys that are not about a row.

use k9rs_core::{Action, Gvr, Key, KeyCode};
use k9rs_tui::keymap::normalize;
use k9rs_tui::{Component, DetailFeed, KeyHint, LayoutOp, PromptMode, Selection};

use super::Root;
use super::views::Kind;
use crate::actions;
use crate::hotkeys;
use crate::keys::{Press, Scope};
use crate::logs::Window;
use crate::msg::CtlMsg;

impl Root {
    /// A key the user's files give a meaning to: it wins over the views' own
    /// bindings (only `override: true` entries can collide with those).
    fn configured_key(&mut self, k: Key) -> Option<Vec<Action>> {
        if let Some(h) = self.hotkeys.get(k) {
            let (command, keep_history) = (h.command.clone(), h.keep_history);
            self.snapshot();
            let selected = self.shell.selection().and_then(|s| s.key);
            let header = &self.shell.header.info;
            let (name, namespace) = selected.map_or_else(
                || (String::new(), header.namespace.clone()),
                |key| {
                    let ns = key.namespace.unwrap_or_else(|| header.namespace.clone());
                    (key.name, ns)
                },
            );
            let command = hotkeys::substitute(
                &command,
                &[
                    ("NAME", &name),
                    ("NAMESPACE", &namespace),
                    ("CONTEXT", &header.context),
                    ("CLUSTER", &header.cluster),
                ],
            );
            let _ = self.ctl.send(CtlMsg::Hotkey {
                command,
                keep_history,
            });
            return Some(vec![Action::Render]);
        }
        // Plugin overrides of keys the table binds itself (sort, movement).
        let selection = self.shell.selection().unwrap_or_default();
        let taken = self.top()?.kind == Kind::Table && self.overridden(k, &selection);
        taken.then(|| self.unhandled_key(k))
    }

    /// Is `k` a plugin's on the selected row of the top view?
    pub(super) fn overridden(&self, k: Key, selection: &Selection) -> bool {
        self.top_gvr().zip(self.top()).is_some_and(|(view, meta)| {
            let selected = selection.key.as_ref();
            actions::overridden(&meta.overrides, view, selected, normalize(k))
        })
    }

    pub(super) fn on_key(&mut self, k: Key) -> Vec<Action> {
        if self.has_dialog() {
            return self.dialog_key(k);
        }
        if self.busy && !(k.ctrl && k.code == KeyCode::Char('c')) {
            if k.code != KeyCode::Esc {
                return Vec::new();
            }
            self.busy = false;
            let _ = self.ctl.send(CtlMsg::CancelAction);
            return vec![Action::Render];
        }
        let prompt = self.shell.prompt().mode();
        if prompt.is_none()
            && !(k.ctrl && k.code == KeyCode::Char('c'))
            && let Some(out) = self.configured_key(k)
        {
            return out;
        }
        if prompt == Some(PromptMode::Filter) && k.ctrl && k.code == KeyCode::Char('s') {
            let text = self.shell.prompt().text().to_owned();
            self.send_on_view(CtlMsg::SaveFilter(text));
            // Accept the filter too: the prompt would hide the confirmation.
            let out = self
                .shell
                .handle_action(&Action::Key(Key::new(KeyCode::Enter)));
            return self.process(out);
        }
        if prompt.is_some() {
            let out = self.shell.handle_action(&Action::Key(k));
            // An accepted filter is part of what the pane shows.
            if prompt == Some(PromptMode::Filter) && self.shell.prompt().mode().is_none() {
                self.snapshot();
            }
            return self.process(out);
        }
        // A key the tree does not use acts on the node, as on a table row.
        let press = if let Some(resource) = self.node_resource(k) {
            self.keys.press(Scope::Table, &resource, k)
        } else {
            let (scope, resource) = self.top().map_or((Scope::Table, ""), |v| {
                let resource = v.gvr.as_ref().map_or("", |g| g.resource.as_str());
                (v.kind.scope(), resource)
            });
            self.keys.press(scope, resource, k)
        };
        self.press = Some(press.clone());
        let out = self.pressed(&press);
        self.press = None;
        out
    }

    /// The resource of the tree node `k` would act on: `None` outside trees and
    /// for the tree's own keys.
    fn node_resource(&self, k: Key) -> Option<String> {
        let tree = self.top().is_some_and(|v| v.kind == Kind::Tree);
        if !tree || self.keys.binds(Scope::Xray, k) {
            return None;
        }
        Some(self.shell.selection()?.key?.gvr.resource.clone())
    }

    /// A key outside prompts and dialogs, already translated to the default
    /// key of the action it stands for.
    fn pressed(&mut self, press: &Press) -> Vec<Action> {
        let k = press.key;
        let top = self.top().map_or(Kind::Table, |v| v.kind);
        if !press.builtin {
            // Every built-in moved away: a plugin may have it (tables only).
            return self.unhandled_key(k);
        }
        let is = |spec: &str, id: &str| {
            press.allows(id) && actions::single_key(spec) == Some(normalize(k))
        };
        if let Some(out) = self.layout_key(press) {
            return out;
        }
        // ctrl-k is *kill* on pod tables, so the palette is on ctrl-p.
        if is("ctrl-p", "palette") {
            self.open_palette();
            return Vec::new();
        }
        if is("?", "help") {
            return self.toggle_view("help");
        }
        if is("ctrl-a", "aliases") {
            return self.toggle_view("aliases");
        }
        let pinned = (1..=9u8).find(|n| is(&format!("alt-{n}"), &format!("context.pinned_{n}")));
        if let Some(n) = pinned {
            self.snapshot();
            let _ = self.ctl.send(CtlMsg::PinnedContext(usize::from(n - 1)));
            return Vec::new();
        }
        // In a tree `-` collapses; the history keeps it everywhere else (or on
        // whatever key `history.last` was moved to).
        let collapses = top == Kind::Tree && press.allows("xray.collapse");
        if is("-", "history.last") && !collapses {
            self.snapshot();
            let _ = self.ctl.send(CtlMsg::LastView);
            return Vec::new();
        }
        if is("ctrl-e", "header.toggle") {
            self.shell.toggle_header();
            return vec![Action::Render];
        }
        if is("ctrl-g", "crumbs.toggle") {
            self.shell.toggle_crumbs();
            return vec![Action::Render];
        }
        if top == Kind::Table && is("shift-c", "table.columns") {
            return self.pick_columns();
        }
        if top == Kind::Table && is("ctrl-s", "table.save") {
            return self.save_table();
        }
        // Same keys as k9s.
        if is("[", "history.back") || is("]", "history.forward") {
            self.snapshot();
            let back = k.code == KeyCode::Char('[');
            let _ = self
                .ctl
                .send(if back { CtlMsg::Back } else { CtlMsg::Forward });
            return Vec::new();
        }
        if is("esc", "view.back") {
            self.snapshot();
        }
        if is("q", "view.quit") {
            return if self.shell.depth() <= 1 {
                if self.shell.layout().has_several_panes() {
                    self.layout_op(LayoutOp::ClosePane, None)
                } else {
                    vec![Action::Quit]
                }
            } else {
                self.close_view()
            };
        }
        let msg = match (top, k.code) {
            (Kind::Detail, KeyCode::Char('o')) if k.ctrl && press.allows("detail.explain") => {
                Some(CtlMsg::Explain(None))
            }
            _ if k.ctrl || k.alt => None,
            (Kind::Detail, KeyCode::Char('D')) if press.allows("detail.diff") => {
                Some(CtlMsg::ToggleDiff)
            }
            (Kind::Detail, KeyCode::Char('a')) if press.allows("detail.values") => {
                Some(CtlMsg::ToggleValues)
            }
            (Kind::Detail, KeyCode::Char('m')) if press.allows("detail.managed") => {
                Some(CtlMsg::ToggleManaged)
            }
            (Kind::Detail, KeyCode::Char('x')) if press.allows("detail.decode") => {
                Some(CtlMsg::ToggleDecode)
            }
            (Kind::Detail, KeyCode::Char('c')) if press.allows("detail.copy") => {
                // A live view copies what it shows now.
                let text = self.top().and_then(|v| {
                    v.feed
                        .as_ref()
                        .and_then(DetailFeed::text)
                        .or(v.text.clone())
                });
                return text.map_or_else(Vec::new, |t| self.copy("view", &t));
            }
            (Kind::Log, KeyCode::Char(c)) => match Window::from_key(c) {
                Some(w) => {
                    self.send_on_view(CtlMsg::LogWindow(w));
                    return vec![Action::Render];
                }
                None => None,
            },
            _ => None,
        };
        if let Some(msg) = msg {
            self.send_on_view(msg);
            return Vec::new();
        }
        let out = self.shell.handle_action(&Action::Key(k));
        self.process(out)
    }

    /// Close the top view, as Esc on an unfiltered one does.
    fn close_view(&mut self) -> Vec<Action> {
        self.snapshot();
        let out = self
            .shell
            .handle_action(&Action::Key(Key::new(KeyCode::Esc)));
        self.process(out)
    }

    /// `?` and `ctrl-a`: open the view, or close it when it is on top (k9s).
    fn toggle_view(&mut self, name: &str) -> Vec<Action> {
        if self.top_gvr().is_some_and(|g| g.resource == name) {
            // The first Esc only clears a filter.
            let filtered = self.shell.selection().is_some_and(|s| !s.filter.is_empty());
            let mut out = self.close_view();
            if filtered {
                out.extend(self.close_view());
            }
            return out;
        }
        self.snapshot();
        let _ = self.ctl.send(CtlMsg::Command(name.to_owned()));
        Vec::new()
    }

    fn open_palette(&mut self) {
        self.snapshot();
        let top = self.top();
        let kind = top.map_or(Kind::Table, |v| v.kind);
        let mut hints = top.map_or_else(Vec::new, |v| v.hints.clone());
        if kind == Kind::Table {
            hints.extend(palette_keys(self.top_gvr()).into_iter().filter_map(|h| {
                let key = self.keys.relabel(Scope::Table, &h.key)?;
                Some(KeyHint {
                    denied: h.denied,
                    ..KeyHint::new(key, h.desc)
                })
            }));
        }
        let _ = self.ctl.send(CtlMsg::Palette { hints });
    }
}

/// Built-in table keys the palette lists besides the view's actions.
fn palette_keys(view: Option<&Gvr>) -> Vec<KeyHint> {
    let mut keys = vec![
        ("y", "YAML"),
        ("d", "Describe"),
        ("shift-e", "Events"),
        ("ctrl-o", "Explain"),
        ("shift-y", "Why"),
        ("shift-t", "Timeline"),
        ("shift-w", "Mark warnings"),
        ("c", "Copy name"),
        ("ctrl-w", "Wide columns"),
        ("[", "Back"),
        ("]", "Forward"),
    ];
    if view.is_some_and(|g| g.resource == "pods") {
        keys.extend([("l", "Logs"), ("shift-h", "Hide/show completed")]);
    }
    keys.into_iter().map(|(k, d)| KeyHint::new(k, d)).collect()
}
