//! Which key does what: the catalogue of built-in actions, `keymap.yaml`, and
//! the `k9s`, `vim` and `emacs` presets.
//!
//! The rest of the program dispatches on the **default** (k9s) key of an
//! action. A remapped key is translated back to it in one place
//! ([`Keys::press`], called by the UI root), together with the actions the
//! press must *not* reach (those that moved away from that key). The tries of
//! `k9rs-tui` only get the remaps too, so that sequences such as `g g` work.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use k9rs_config::UserFiles;
use k9rs_config::k9s::{KeyList, KeymapFile};
use k9rs_core::{Key, KeyCode};
use k9rs_resources::Registry;
use k9rs_resources::actions::ACTIONS;
use k9rs_tui::keymap::{Context, Preset, ids, normalize};
use k9rs_tui::{KeySpec, Keymap};

use crate::actions::table_keymap_for;
use crate::config_errors::Problem;

/// Where a binding applies; the sections of `keymap.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Every view.
    Global,
    /// Resource tables.
    Table,
    /// Text views.
    Detail,
    /// Log views.
    Logs,
    /// The `:xray` tree.
    Xray,
    /// `:pulses` and `:capacity`.
    Panels,
}

impl Scope {
    /// The section name in `keymap.yaml`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Table => "table",
            Self::Detail => "detail",
            Self::Logs => "logs",
            Self::Xray => "xray",
            Self::Panels => "panels",
        }
    }
}

/// `(id, default keys)` of actions that are in neither a trie nor the action
/// table of `k9rs-resources`.
type Fixed = &'static [(&'static str, &'static [&'static str])];

const GLOBAL: Fixed = &[
    ("prompt.command", &[":"]),
    ("prompt.filter", &["/"]),
    ("view.back", &["esc"]),
    ("view.quit", &["q"]),
    ("palette", &["ctrl-p"]),
    ("history.back", &["["]),
    ("history.forward", &["]"]),
    ("history.last", &["-"]),
    ("help", &["?"]),
    ("aliases", &["ctrl-a"]),
    ("header.toggle", &["ctrl-e"]),
    ("crumbs.toggle", &["ctrl-g"]),
    ("context.pinned_1", &["alt-1"]),
    ("context.pinned_2", &["alt-2"]),
    ("context.pinned_3", &["alt-3"]),
    ("context.pinned_4", &["alt-4"]),
    ("context.pinned_5", &["alt-5"]),
    ("context.pinned_6", &["alt-6"]),
    ("context.pinned_7", &["alt-7"]),
    ("context.pinned_8", &["alt-8"]),
    ("context.pinned_9", &["alt-9"]),
    ("tab.new", &["alt-t"]),
    ("tab.close", &["alt-w"]),
    ("tab.next", &["}"]),
    ("tab.prev", &["{"]),
    ("tab.go_1", &["f1"]),
    ("tab.go_2", &["f2"]),
    ("tab.go_3", &["f3"]),
    ("tab.go_4", &["f4"]),
    ("tab.go_5", &["f5"]),
    ("tab.go_6", &["f6"]),
    ("tab.go_7", &["f7"]),
    ("tab.go_8", &["f8"]),
    ("tab.go_9", &["f9"]),
    ("pane.split_vertical", &["alt-v"]),
    ("pane.split_horizontal", &["alt-h"]),
    ("pane.focus_next", &["alt-o"]),
    ("pane.close", &["alt-q"]),
];

const TABLE: Fixed = &[
    ("table.events", &["shift-e"]),
    ("table.why", &["shift-y"]),
    ("table.timeline", &["shift-t"]),
    ("node.debug", &["shift-d"]),
    ("table.copy", &["c"]),
    ("table.copy_namespace", &["n"]),
    ("table.warp", &["w"]),
    ("context.rename", &["r"]),
    ("table.xray", &["shift-x"]),
    ("table.explain", &["ctrl-o"]),
    ("table.warnings", &["shift-w"]),
    ("table.save", &["ctrl-s"]),
    ("table.columns", &["shift-c"]),
    ("namespace.all", &["0"]),
    ("namespace.favorite_1", &["1"]),
    ("namespace.favorite_2", &["2"]),
    ("namespace.favorite_3", &["3"]),
    ("namespace.favorite_4", &["4"]),
    ("namespace.favorite_5", &["5"]),
    ("namespace.favorite_6", &["6"]),
    ("namespace.favorite_7", &["7"]),
    ("namespace.favorite_8", &["8"]),
    ("namespace.favorite_9", &["9"]),
    ("helm.values", &["v"]),
    ("helm.manifest", &["m"]),
    ("helm.notes", &["n"]),
    ("helm.diff", &["shift-d"]),
    ("helm.rollback", &["r"]),
];

const DETAIL: Fixed = &[
    ("detail.diff", &["shift-d"]),
    ("detail.values", &["a"]),
    ("detail.managed", &["m"]),
    ("detail.decode", &["x"]),
    ("detail.copy", &["c"]),
    ("detail.explain", &["ctrl-o"]),
];

const LOGS: Fixed = &[
    ("logs.follow", &["f"]),
    ("logs.timestamps", &["t"]),
    ("logs.utc", &["shift-t"]),
    ("logs.source", &["p"]),
    ("logs.sources", &["shift-p"]),
    ("logs.json", &["shift-j"]),
    ("logs.level", &["shift-l"]),
    ("logs.pipe", &["|"]),
    ("logs.jaq", &["shift-e"]),
    ("logs.clear", &["c"]),
    ("logs.save", &["s", "ctrl-s"]),
    ("logs.mark", &["m"]),
    ("logs.all_containers", &["a"]),
    ("logs.column_lock", &["shift-k"]),
    ("logs.tail", &["0"]),
    ("logs.head", &["1"]),
    ("logs.since_1m", &["2"]),
    ("logs.since_5m", &["3"]),
    ("logs.since_15m", &["4"]),
    ("logs.since_30m", &["5"]),
    ("logs.since_1h", &["6"]),
];

const XRAY: Fixed = &[
    ("nav.up", &["up", "k"]),
    ("nav.down", &["down", "j"]),
    ("nav.top", &["home", "g"]),
    ("nav.bottom", &["end", "shift-g"]),
    ("nav.left", &["left"]),
    ("nav.right", &["right"]),
    ("xray.mark", &["space"]),
    ("xray.mark_range", &["ctrl-space"]),
    ("xray.mark_clear", &["ctrl-\\"]),
    ("xray.collapse", &["-"]),
    ("table.enter", &["enter"]),
];

const PANELS: Fixed = &[
    ("nav.up", &["up", "k"]),
    ("nav.down", &["down", "j"]),
    ("nav.left", &["left", "h"]),
    ("nav.right", &["right", "l"]),
    ("nav.top", &["home", "g"]),
    ("nav.bottom", &["end", "shift-g"]),
    ("nav.page_up", &["pageup"]),
    ("nav.page_down", &["pagedown"]),
    ("table.enter", &["enter"]),
    ("panel.back", &["backspace"]),
    ("panel.next_tab", &["tab"]),
    ("why.refresh", &["r"]),
    ("capacity.sort_name", &["shift-n"]),
    ("capacity.sort_cpu", &["shift-c"]),
    ("capacity.sort_mem", &["shift-m"]),
    ("capacity.sort_pods", &["shift-p"]),
    ("capacity.sort_next", &[">"]),
    ("capacity.sort_prev", &["<"]),
    ("capacity.reverse", &["shift-i"]),
];

/// Trie actions of tables, and of text and log views.
const TABLE_TRIE: &[&str] = &[
    ids::UP,
    ids::DOWN,
    ids::TOP,
    ids::BOTTOM,
    ids::PAGE_UP,
    ids::PAGE_DOWN,
    ids::HALF_UP,
    ids::HALF_DOWN,
    ids::LEFT,
    ids::RIGHT,
    ids::MARK,
    ids::MARK_RANGE,
    ids::MARK_CLEAR,
    ids::TOGGLE_WIDE,
    ids::SORT_NAME,
    ids::SORT_AGE,
    ids::SORT_STATUS,
    ids::SORT_SELECTED,
    ids::COLUMN_PREV,
    ids::COLUMN_NEXT,
    ids::HIDE_COMPLETED,
    ids::FAULTS,
    ids::ENTER,
];
const TEXT_TRIE: &[&str] = &[
    ids::UP,
    ids::DOWN,
    ids::TOP,
    ids::BOTTOM,
    ids::PAGE_UP,
    ids::PAGE_DOWN,
    ids::HALF_UP,
    ids::HALF_DOWN,
    ids::LEFT,
    ids::RIGHT,
    ids::TOGGLE_WIDE,
    ids::SEARCH_NEXT,
    ids::SEARCH_PREV,
];

/// The bindings of preset `name` (`k9rs.keymap`, `--keymap`) with the
/// `keymap.yaml` of `dir` applied, and what is wrong with either.
#[must_use]
pub fn load_configured(name: &str, dir: Option<&std::path::Path>) -> (Arc<Keys>, Vec<Problem>) {
    let mut problems = Vec::new();
    let preset = match name {
        "vim" => Preset::Vim,
        "emacs" => Preset::Emacs,
        "" | "default" | "k9s" => Preset::K9s,
        other => {
            problems.push(Problem::new(
                "config.yaml",
                format!("unknown k9rs.keymap {other:?} (k9s, vim or emacs); using the k9s keys"),
            ));
            Preset::K9s
        }
    };
    // `user_config::load` reports what is wrong with the file itself.
    let file = dir
        .map(|d| UserFiles::load(d).value.keymap)
        .unwrap_or_default();
    let (keys, unusable) = Keys::load(preset, &file);
    for p in unusable {
        tracing::warn!("keymap: {p}");
        problems.push(Problem::new("keymap.yaml", p));
    }
    (Arc::new(keys), problems)
}

/// The bindings `--keymap emacs` moves before `keymap.yaml` is applied:
/// `ctrl-n`/`ctrl-p` move the cursor, `ctrl-s` searches, `alt-x` (M-x) is the
/// palette. `ctrl-f`/`ctrl-b` already page in the k9s keys.
const EMACS: &[(Scope, &str, &[&str])] = &[
    (Scope::Table, ids::UP, &["up", "k", "ctrl-p"]),
    (Scope::Table, ids::DOWN, &["down", "j", "ctrl-n"]),
    (Scope::Detail, ids::UP, &["up", "k", "ctrl-p"]),
    (Scope::Detail, ids::DOWN, &["down", "j", "ctrl-n"]),
    (Scope::Logs, ids::UP, &["up", "k", "ctrl-p"]),
    (Scope::Logs, ids::DOWN, &["down", "j", "ctrl-n"]),
    (Scope::Xray, ids::UP, &["up", "k", "ctrl-p"]),
    (Scope::Xray, ids::DOWN, &["down", "j", "ctrl-n"]),
    (Scope::Panels, ids::UP, &["up", "k", "ctrl-p"]),
    (Scope::Panels, ids::DOWN, &["down", "j", "ctrl-n"]),
    (Scope::Global, "prompt.filter", &["/", "ctrl-s"]),
    (Scope::Global, "palette", &["alt-x"]),
    (Scope::Table, "create", &["alt-n"]),
    (Scope::Table, "table.save", &["alt-s"]),
    (Scope::Logs, "logs.save", &["s"]),
];

#[derive(Debug, Clone)]
struct Entry {
    scope: Scope,
    id: &'static str,
    /// The k9s keys; dispatch happens on these.
    default: Vec<KeySpec>,
    /// The keys in effect.
    keys: Vec<KeySpec>,
    /// Bound in a trie of `k9rs-tui`.
    trie: bool,
}

impl Entry {
    fn changed(&self) -> bool {
        self.keys != self.default
    }

    /// Does a sequence in effect start with `key`?
    fn holds(&self, key: Key) -> bool {
        self.keys.iter().any(|s| s.keys().first() == Some(&key))
    }

    /// The default key the program dispatches on.
    fn canonical(&self) -> Option<Key> {
        self.default.iter().find_map(single)
    }

    fn has_default(&self, key: Key) -> bool {
        self.default.iter().any(|s| single(s) == Some(key))
    }
}

fn single(s: &KeySpec) -> Option<Key> {
    match s.keys() {
        [k] => Some(*k),
        _ => None,
    }
}

fn specs(keys: &[&str]) -> Vec<KeySpec> {
    keys.iter().filter_map(|k| k.parse().ok()).collect()
}

/// What a pressed key means in a view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Press {
    /// The key to dispatch on.
    pub key: Key,
    /// Actions this press must not reach (they were moved off the key).
    pub excluded: Vec<&'static str>,
    /// Is any built-in action left on the key?
    pub builtin: bool,
    /// May plugins take it? Not when it is a remapped built-in.
    pub plugins: bool,
}

impl Press {
    /// A key that means what it always did.
    #[must_use]
    pub fn plain(key: Key) -> Self {
        Self {
            key,
            excluded: Vec::new(),
            builtin: true,
            plugins: true,
        }
    }

    /// Is `id` reachable by this press?
    #[must_use]
    pub fn allows(&self, id: &str) -> bool {
        self.builtin && !self.excluded.contains(&id)
    }
}

/// The bindings in effect.
#[derive(Debug, Clone)]
pub struct Keys {
    preset: Preset,
    entries: Vec<Entry>,
    /// Actions of the action table per resource plural (built-in kinds).
    kinds: BTreeMap<String, Vec<&'static str>>,
}

impl Default for Keys {
    fn default() -> Self {
        Self::new(Preset::K9s)
    }
}

impl Keys {
    /// The bindings of a preset.
    #[must_use]
    pub fn new(preset: Preset) -> Self {
        let mut entries = Vec::new();
        let mut add = |scope, id: &'static str, default: Vec<KeySpec>, trie| {
            entries.push(Entry {
                scope,
                id,
                keys: default.clone(),
                default,
                trie,
            });
        };
        let fixed = |list: Fixed| list.iter().map(|(id, keys)| (*id, specs(keys)));
        for (id, keys) in fixed(GLOBAL) {
            add(Scope::Global, id, keys, false);
        }
        let table = table_keymap_for(preset);
        for id in TABLE_TRIE {
            add(Scope::Table, id, table.keys_for(id).to_vec(), true);
        }
        for a in ACTIONS {
            add(Scope::Table, a.id, specs(a.default_keys), false);
        }
        for (id, keys) in fixed(TABLE) {
            add(Scope::Table, id, keys, false);
        }
        let text = Keymap::preset_for(preset, Context::Detail);
        for (scope, list) in [(Scope::Detail, DETAIL), (Scope::Logs, LOGS)] {
            for id in TEXT_TRIE {
                add(scope, id, text.keys_for(id).to_vec(), true);
            }
            for (id, keys) in fixed(list) {
                add(scope, id, keys, false);
            }
        }
        for (scope, list) in [(Scope::Xray, XRAY), (Scope::Panels, PANELS)] {
            for (id, keys) in fixed(list) {
                add(scope, id, keys, false);
            }
        }
        let mut kinds: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        for d in Registry::builtin().iter() {
            let list = kinds.entry(d.gvr.resource.clone()).or_default();
            list.extend(
                ACTIONS
                    .iter()
                    .filter(|a| d.capabilities.contains(&a.requires))
                    .filter(|a| {
                        a.resources.is_empty() || a.resources.contains(&d.gvr.resource.as_str())
                    })
                    .map(|a| a.id),
            );
        }
        let mut keys = Self {
            preset,
            entries,
            kinds,
        };
        if preset == Preset::Emacs {
            for (scope, id, list) in EMACS {
                if let Some(e) = keys.entry_mut(*scope, id) {
                    e.keys = specs(list);
                }
            }
        }
        keys
    }

    /// The preset these bindings started from.
    #[must_use]
    pub fn preset(&self) -> Preset {
        self.preset
    }

    fn entry_mut(&mut self, scope: Scope, id: &str) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|e| e.scope == scope && e.id == id)
    }

    /// Is `id` offered in table views of `resource`?
    pub(crate) fn applies(&self, id: &str, resource: &str) -> bool {
        if id.starts_with("helm.") {
            return resource == "releases";
        }
        if id == "node.debug" {
            return resource == "nodes";
        }
        if id == "context.rename" {
            return resource == "contexts";
        }
        // Rows that are not objects have no health and no history.
        if matches!(id, "table.why" | "table.timeline") {
            return !matches!(resource, "releases" | "contexts" | "aliases" | "help")
                && !resource.starts_with("used-by(");
        }
        // `n` is a release's notes.
        if matches!(id, "table.copy_namespace" | "table.warp") {
            return !matches!(resource, "releases" | "contexts" | "aliases" | "help");
        }
        if resource.starts_with("used-by(") {
            return !ACTIONS.iter().any(|a| a.id == id);
        }
        if id == "used_by" {
            return k9rs_resources::usedby::USED_BY.contains(&resource);
        }
        if id == ids::HIDE_COMPLETED {
            return resource == "pods";
        }
        if !ACTIONS.iter().any(|a| a.id == id) {
            return true;
        }
        match resource {
            "releases" => matches!(id, "yaml" | "describe" | "delete"),
            "portforwards" => id == "delete",
            "contexts" | "aliases" | "help" | "warnings" | "history" => false,
            _ => match self.kinds.get(resource) {
                Some(list) => list.contains(&id),
                // A custom resource.
                None => matches!(
                    id,
                    "yaml" | "describe" | "edit" | "delete" | "scale" | "create" | "jump_owner"
                ),
            },
        }
    }

    /// Can two entries be asked for the same key press?
    fn overlap(&self, a: &Entry, b: &Entry) -> bool {
        if a.scope == Scope::Global || b.scope == Scope::Global {
            return true;
        }
        if a.scope != b.scope {
            return false;
        }
        a.scope != Scope::Table
            || self
                .kinds
                .keys()
                .map(String::as_str)
                .chain(["releases", "portforwards", "contexts"])
                .any(|r| self.applies(a.id, r) && self.applies(b.id, r))
    }

    /// Apply `keymap.yaml` on top of a preset. Entries that cannot be used are
    /// left at the preset's keys and described in the second value.
    #[must_use]
    pub fn load(preset: Preset, file: &KeymapFile) -> (Self, Vec<String>) {
        let mut keys = Self::new(preset);
        let before: Vec<Vec<KeySpec>> = keys.entries.iter().map(|e| e.keys.clone()).collect();
        let mut problems = Vec::new();
        let sections = [
            (Scope::Global, &file.global),
            (Scope::Table, &file.table),
            (Scope::Detail, &file.detail),
            (Scope::Logs, &file.logs),
            (Scope::Xray, &file.xray),
            (Scope::Panels, &file.panels),
        ];
        // The user's entries, in file-section order.
        let mut touched: Vec<usize> = Vec::new();
        for id in &file.unbind {
            let found = keys.indices(Scope::Global, id);
            if found.is_empty() {
                problems.push(keys.unknown(None, id));
            }
            for i in found {
                keys.entries[i].keys.clear();
            }
        }
        for (scope, section) in sections {
            for (id, list) in section {
                let found = keys.indices(scope, id);
                if found.is_empty() {
                    problems.push(keys.unknown(Some(scope), id));
                    continue;
                }
                let parsed = match parse_list(list.as_ref()) {
                    Ok(p) => p,
                    Err(bad) => {
                        problems.push(format!(
                            "{}.{id}: cannot parse key {bad:?}; write it like \"ctrl-d\", \
                             \"shift-f\", \"alt-x\", \"f5\" or \"space\"",
                            scope.name()
                        ));
                        continue;
                    }
                };
                for i in found {
                    let e = &keys.entries[i];
                    if !e.trie && parsed.iter().any(|s| single(s).is_none()) {
                        problems.push(format!(
                            "{}.{id}: only movement, mark and sort actions can take a key \
                             sequence; give it a single key",
                            e.scope.name()
                        ));
                        continue;
                    }
                    if parsed
                        .iter()
                        .flat_map(KeySpec::keys)
                        .any(|k| k.ctrl && k.code == KeyCode::Char('c'))
                    {
                        problems.push(format!(
                            "{}.{id}: ctrl-c always quits; choose another key",
                            e.scope.name()
                        ));
                        continue;
                    }
                    keys.entries[i].keys.clone_from(&parsed);
                    touched.retain(|t| *t != i);
                    touched.push(i);
                }
            }
        }
        // Reject clashing entries one at a time: the later one loses.
        while let Some((i, spec, other)) = touched.iter().rev().find_map(|&i| {
            keys.clash(i, &before[i])
                .map(|(spec, other)| (i, spec, other))
        }) {
            let (e, o) = (&keys.entries[i], &keys.entries[other]);
            problems.push(format!(
                "{}.{}: `{spec}` is already `{}` ({}); not changed. Move or unbind `{}` too, \
                 or choose another key",
                e.scope.name(),
                e.id,
                o.id,
                o.scope.name(),
                o.id
            ));
            keys.entries[i].keys.clone_from(&before[i]);
            touched.retain(|t| *t != i);
        }
        keys.give_way(&touched);
        (keys, problems)
    }

    /// Take the keys the user's entries `touched` claim off the actions that
    /// [yield](yields) and were left alone, where both apply.
    fn give_way(&mut self, touched: &[usize]) {
        let lost: Vec<(usize, Vec<Key>)> = (0..self.entries.len())
            .filter(|i| !touched.contains(i) && yields(&self.entries[*i]))
            .map(|i| {
                let claimed = touched
                    .iter()
                    .filter(|&&t| self.overlap(&self.entries[t], &self.entries[i]))
                    .flat_map(|&t| &self.entries[t].keys)
                    .filter_map(|s| s.keys().first().copied())
                    .collect();
                (i, claimed)
            })
            .collect();
        for (i, claimed) in lost {
            self.entries[i]
                .keys
                .retain(|s| !s.keys().iter().any(|k| claimed.contains(k)));
        }
    }

    /// The first new key of entry `i` that another entry holds.
    fn clash(&self, i: usize, before: &[KeySpec]) -> Option<(KeySpec, usize)> {
        let e = &self.entries[i];
        e.keys
            .iter()
            .filter(|s| !before.contains(s) && !e.default.contains(s))
            .find_map(|spec| {
                self.entries
                    .iter()
                    .enumerate()
                    .find(|(j, o)| {
                        *j != i
                            && !yields(o)
                            && self.overlap(e, o)
                            && o.keys.iter().any(|t| {
                                let n = t.keys().len().min(spec.keys().len());
                                t.keys()[..n] == spec.keys()[..n]
                            })
                    })
                    .map(|(j, _)| (spec.clone(), j))
            })
    }

    /// Entries named `id` in `scope`; a global section reaches every scope.
    fn indices(&self, scope: Scope, id: &str) -> Vec<usize> {
        let exact: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.id == id && e.scope == scope)
            .map(|(i, _)| i)
            .collect();
        if !exact.is_empty() || scope != Scope::Global {
            return exact;
        }
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.id == id)
            .map(|(i, _)| i)
            .collect()
    }

    fn unknown(&self, scope: Option<Scope>, id: &str) -> String {
        let at = scope.map_or_else(|| "unbind".to_owned(), |s| s.name().to_owned());
        let elsewhere: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| e.id == id)
            .map(|e| e.scope.name())
            .collect();
        let hint = if elsewhere.is_empty() {
            self.entries
                .iter()
                .map(|e| (distance(id, e.id), e.id))
                .min()
                .filter(|(d, _)| *d <= 3)
                .map_or_else(
                    || "see docs/KEYBINDINGS.md for the action ids".to_owned(),
                    |(_, near)| format!("did you mean `{near}`?"),
                )
        } else {
            format!("it belongs under `{}:`", elsewhere.join("` or `"))
        };
        format!("{at}: unknown action `{id}`; {hint}")
    }

    /// Does a view of `scope` itself (or every view) use `key`?
    #[must_use]
    pub fn binds(&self, scope: Scope, key: Key) -> bool {
        let key = normalize(key);
        self.entries
            .iter()
            .filter(|e| e.scope == scope || e.scope == Scope::Global)
            .any(|e| e.holds(key) || e.has_default(key))
    }

    /// What `key` means in a view of `scope` (for tables, of `resource`).
    #[must_use]
    pub fn press(&self, scope: Scope, resource: &str, key: Key) -> Press {
        let key = normalize(key);
        let active = || {
            self.entries
                .iter()
                .filter(move |e| e.scope == scope || e.scope == Scope::Global)
        };
        let usable = |e: &Entry| e.scope != Scope::Table || self.applies(e.id, resource);
        let remapped = active().find(|e| {
            e.changed()
                && !e.has_default(key)
                && usable(e)
                && e.keys.iter().any(|s| single(s) == Some(key))
        });
        if let Some(e) = remapped
            && let Some(canonical) = e.canonical()
        {
            return Press {
                key: canonical,
                excluded: active()
                    .filter(|o| o.id != e.id && o.has_default(canonical))
                    .map(|o| o.id)
                    .collect(),
                builtin: true,
                plugins: false,
            };
        }
        let excluded: Vec<&'static str> = active()
            .filter(|e| e.has_default(key) && !e.holds(key))
            .map(|e| e.id)
            .collect();
        let builtin = excluded.is_empty() || active().any(|e| e.holds(key) && usable(e));
        Press {
            key,
            excluded,
            builtin,
            plugins: true,
        }
    }

    /// The first key in effect for `id`, `None` when it is unbound.
    #[must_use]
    pub fn first(&self, scope: Scope, id: &str) -> Option<String> {
        self.entries
            .iter()
            .find(|e| e.scope == scope && e.id == id)
            .and_then(|e| e.keys.first())
            .map(written)
    }

    /// The keys of `id` for help text: `a / b`, or `(unbound)`.
    #[must_use]
    pub fn show(&self, scope: Scope, id: &str) -> String {
        let keys: Vec<String> = self
            .entries
            .iter()
            .find(|e| e.scope == scope && e.id == id)
            .map(|e| e.keys.iter().map(written).collect())
            .unwrap_or_default();
        if keys.is_empty() {
            "(unbound)".to_owned()
        } else {
            keys.join(" / ")
        }
    }

    /// Fill `{id}` and `{scope:id}` placeholders of a help line with the first
    /// key of the action (scope defaults to `table`, then `global`).
    #[must_use]
    pub fn expand(&self, text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some((head, tail)) = rest.split_once('{') {
            out.push_str(head);
            let Some((name, tail)) = tail.split_once('}') else {
                out.push('{');
                rest = tail;
                continue;
            };
            let found = self.entries.iter().find(|e| match name.split_once(':') {
                Some((scope, id)) => e.scope.name() == scope && e.id == id,
                None => e.id == name && matches!(e.scope, Scope::Table | Scope::Global),
            });
            if let Some(e) = found {
                let first = e.keys.first();
                out.push_str(&first.map_or_else(|| "(unbound)".to_owned(), written));
            } else {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
            rest = tail;
        }
        out + rest
    }

    /// What a footer hint written with a default key should show in a view of
    /// `scope`: `None` drops the hint. Hints built from a trie already show the
    /// keys in effect.
    #[must_use]
    pub fn relabel(&self, scope: Scope, hint: &str) -> Option<String> {
        let inner = hint
            .strip_prefix('<')
            .and_then(|h| h.strip_suffix('>'))
            .unwrap_or(hint);
        let Some(key) = inner.parse::<KeySpec>().ok().as_ref().and_then(single) else {
            return Some(inner.to_owned());
        };
        // Log view hints are all written by hand.
        let found = self.entries.iter().find(|e| {
            (e.scope == scope || e.scope == Scope::Global)
                && (!e.trie || scope == Scope::Logs)
                && e.has_default(key)
        });
        match found {
            Some(e) if e.changed() && !e.keys.iter().any(|s| single(s) == Some(key)) => {
                e.keys.first().map(written)
            }
            _ => Some(inner.to_owned()),
        }
    }

    fn trie(&self, base: Keymap, scope: Scope) -> Keymap {
        let overrides: HashMap<String, Vec<KeySpec>> = self
            .entries
            .iter()
            .filter(|e| e.scope == scope && e.trie && e.changed())
            .map(|e| {
                let mut keys = e.keys.clone();
                // The translated form of a remapped key must still be bound.
                if !keys.is_empty()
                    && let Some(c) = e.default.iter().find(|s| single(s).is_some())
                    && !keys.contains(c)
                {
                    keys.push(c.clone());
                }
                (e.id.to_owned(), keys)
            })
            .collect();
        base.with_overrides(&overrides).0
    }

    /// The trie of table views.
    #[must_use]
    pub fn table_keymap(&self) -> Keymap {
        self.trie(table_keymap_for(self.preset), Scope::Table)
    }

    /// The trie of text views.
    #[must_use]
    pub fn detail_keymap(&self) -> Keymap {
        self.trie(
            Keymap::preset_for(self.preset, Context::Detail),
            Scope::Detail,
        )
    }

    /// The trie of log views.
    #[must_use]
    pub fn logs_keymap(&self) -> Keymap {
        self.trie(
            Keymap::preset_for(self.preset, Context::Detail),
            Scope::Logs,
        )
    }

    /// The keys built-in actions are on: what plugins must not take without
    /// `override: true`. Keys only the actions of some kinds hold are left
    /// out: see [`Self::kind_keys`].
    #[must_use]
    pub fn builtin_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .entries
            .iter()
            .filter(|e| !soft(e) && !local(e))
            .filter(|e| match e.scope {
                Scope::Global | Scope::Table => true,
                // Text view trie keys were never free either.
                Scope::Detail => e.trie,
                _ => false,
            })
            .flat_map(|e| &e.keys)
            .map(ToString::to_string)
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// The single keys in effect for `id`.
    #[must_use]
    pub fn held(&self, scope: Scope, id: &str) -> Vec<Key> {
        self.entries
            .iter()
            .filter(|e| e.scope == scope && e.id == id)
            .flat_map(|e| e.keys.iter().filter_map(single))
            .collect()
    }

    /// Keys that are built in only on some kinds, with those kinds (resource
    /// plurals): the keys of the Flux and Argo CD actions (ADR-0012) that no
    /// action of every view holds. A plugin on one of them keeps it elsewhere
    /// and is shadowed on these kinds, unless it has `override: true`.
    #[must_use]
    pub fn kind_keys(&self) -> Vec<(Key, Vec<String>)> {
        let everywhere: Vec<Key> = self
            .builtin_keys()
            .iter()
            .filter_map(|k| k.parse::<KeySpec>().ok().as_ref().and_then(single))
            .collect();
        let mut out: Vec<(Key, Vec<String>)> = Vec::new();
        for e in self.entries.iter().filter(|e| local(e)) {
            for key in e.keys.iter().filter_map(single) {
                if everywhere.contains(&key) {
                    continue;
                }
                let kinds = self
                    .kinds
                    .iter()
                    .filter(|(_, ids)| ids.contains(&e.id))
                    .map(|(kind, _)| kind.clone());
                match out.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, list)) => list.extend(kinds),
                    None => out.push((key, kinds.collect())),
                }
            }
        }
        for (_, list) in &mut out {
            list.sort();
            list.dedup();
        }
        out
    }

    /// Every key some view binds (hot keys work in all of them).
    #[must_use]
    pub fn all_view_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .entries
            .iter()
            .filter(|e| e.scope != Scope::Panels && !soft(e))
            .flat_map(|e| &e.keys)
            .map(ToString::to_string)
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// Every `(scope, id)`, for documentation checks.
    pub fn actions(&self) -> impl Iterator<Item = (Scope, &'static str)> + '_ {
        self.entries.iter().map(|e| (e.scope, e.id))
    }
}

/// Keys that came after many a `keymap.yaml`: the tab and pane keys, why and
/// timeline (ADR-0013) and the Flux and Argo CD keys (ADR-0012). Unless the user
/// moved one, it gives way to whatever else they put on its key.
fn yields(e: &Entry) -> bool {
    (e.id.starts_with("tab.")
        || e.id.starts_with("pane.")
        || matches!(e.id, "table.why" | "table.timeline")
        || local(e))
        && !e.changed()
}

/// An action whose keys are built in only on the kinds that offer it
/// ([`ActionDef::local_keys`](k9rs_resources::actions::ActionDef::local_keys)).
fn local(e: &Entry) -> bool {
    e.scope == Scope::Table && ACTIONS.iter().any(|a| a.id == e.id && a.local_keys)
}

/// Keys that do nothing until there is something for them to do (tab `n`), so
/// hot keys and plugins may still be put on them.
fn soft(e: &Entry) -> bool {
    e.id.starts_with("tab.go_") && !e.changed()
}

/// A key as the documentation writes it: `shift-f`, not `F`.
fn written(spec: &KeySpec) -> String {
    spec.to_string()
        .split(' ')
        .map(|part| {
            let (mods, base) = match part.rsplit_once('-') {
                Some((mods, base)) if !base.is_empty() => (format!("{mods}-"), base),
                _ => (String::new(), part),
            };
            let mut chars = base.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_uppercase() => {
                    format!("{mods}shift-{}", c.to_ascii_lowercase())
                }
                _ => part.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_list(list: Option<&KeyList>) -> Result<Vec<KeySpec>, String> {
    list.map_or(&[][..], KeyList::keys)
        .iter()
        .map(|k| k.parse().map_err(|_| k.clone()))
        .collect()
}

/// Levenshtein distance, for "did you mean".
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (prev + usize::from(ca != *cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> Key {
        s.parse::<KeySpec>().expect("key").keys()[0]
    }

    fn load(yaml: &str) -> (Keys, Vec<String>) {
        let file = k9rs_config::parse_keymap("keymap.yaml", yaml)
            .expect("yaml")
            .value;
        Keys::load(Preset::K9s, &file)
    }

    /// A view's own default key that is also a global one: one of the two is
    /// dead unless the root knows which wins. `gone` are the pairs it does.
    #[test]
    fn default_keys_do_not_clash_with_the_global_ones() {
        let known = [(Scope::Xray, "xray.collapse", "history.last")];
        let mut clashes = Vec::new();
        for preset in [Preset::K9s, Preset::Vim, Preset::Emacs] {
            let keys = Keys::new(preset);
            let global = keys.entries.iter().filter(|e| e.scope == Scope::Global);
            for g in global.filter(|e| !soft(e)) {
                for e in keys.entries.iter().filter(|e| e.scope != Scope::Global) {
                    let shared = e.keys.iter().any(|s| {
                        g.keys.iter().any(|t| {
                            let n = s.keys().len().min(t.keys().len());
                            s.keys()[..n] == t.keys()[..n]
                        })
                    });
                    // The same action under the same name is one binding.
                    if shared && g.id != e.id && !known.contains(&(e.scope, e.id, g.id)) {
                        clashes.push(format!(
                            "{preset:?} {}: {} and {}",
                            e.scope.name(),
                            e.id,
                            g.id
                        ));
                    }
                }
            }
        }
        assert!(clashes.is_empty(), "{clashes:#?}");
    }

    /// Two actions of one view (for tables: of one kind) never share a key.
    #[test]
    fn default_keys_do_not_clash_within_a_view() {
        // `c` cordons nodes unless read-only, else it copies the name.
        let known = [("cordon", "table.copy")];
        let mut clashes = Vec::new();
        for preset in [Preset::K9s, Preset::Vim, Preset::Emacs] {
            let keys = Keys::new(preset);
            for (i, a) in keys.entries.iter().enumerate() {
                for b in &keys.entries[i + 1..] {
                    if a.scope == Scope::Global || a.scope != b.scope || !keys.overlap(a, b) {
                        continue;
                    }
                    let shared = a.keys.iter().any(|s| {
                        b.keys.iter().any(|t| {
                            let n = s.keys().len().min(t.keys().len());
                            s.keys()[..n] == t.keys()[..n]
                        })
                    });
                    if shared && a.id != b.id && !known.contains(&(a.id, b.id)) {
                        clashes.push(format!("{preset:?} {}: {} {}", a.scope.name(), a.id, b.id));
                    }
                }
            }
        }
        assert!(clashes.is_empty(), "{clashes:#?}");
    }

    #[test]
    fn a_remapped_action_answers_to_the_new_key_only() {
        let (keys, problems) = load("table:\n  delete: ctrl-x\nlogs:\n  logs.follow: [shift-f]\n");
        assert!(problems.is_empty(), "{problems:?}");
        let p = keys.press(Scope::Table, "pods", k("ctrl-x"));
        assert_eq!(
            (p.key, p.plugins, p.allows("delete")),
            (k("ctrl-d"), false, true)
        );
        let old = keys.press(Scope::Table, "pods", k("ctrl-d"));
        assert_eq!((old.builtin, old.plugins), (false, true));
        assert_eq!(keys.press(Scope::Logs, "", k("shift-f")).key, k("f"));
        assert!(!keys.press(Scope::Logs, "", k("f")).builtin);
        assert_eq!(
            keys.first(Scope::Table, "delete").as_deref(),
            Some("ctrl-x")
        );
        assert_eq!(keys.expand("{delete} / {yaml}"), "ctrl-x / y");
        assert!(keys.builtin_keys().contains(&"ctrl-x".to_owned()));
        assert!(
            !load("table:\n  kill: []\n")
                .0
                .builtin_keys()
                .contains(&"ctrl-k".to_owned())
        );
    }

    #[test]
    fn a_shared_default_key_moves_one_action_only() {
        let (keys, problems) = load("table:\n  scale: shift-z\n");
        assert!(problems.is_empty(), "{problems:?}");
        // `s` still is the shell on pods and nothing on deployments.
        let s = keys.press(Scope::Table, "pods", k("s"));
        assert!(s.builtin && s.allows("shell") && !s.allows("scale"));
        assert!(!keys.press(Scope::Table, "deployments", k("s")).builtin);
        let z = keys.press(Scope::Table, "deployments", k("shift-z"));
        assert!(z.allows("scale") && !z.allows("shell"));
        // Drain is nodes only and kill pods only, so they may share a key.
        let (_, problems) = load("table:\n  drain: ctrl-k\n");
        assert!(problems.is_empty(), "{problems:?}");
        let (_, problems) = load("table:\n  drain: d\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn swaps_and_unbind() {
        let (keys, problems) = load("table:\n  yaml: d\n  describe: y\nunbind: [kill]\n");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(keys.press(Scope::Table, "pods", k("d")).key, k("y"));
        assert_eq!(keys.press(Scope::Table, "pods", k("y")).key, k("d"));
        assert!(!keys.press(Scope::Table, "pods", k("ctrl-k")).builtin);
        assert_eq!(keys.show(Scope::Table, "kill"), "(unbound)");
        assert_eq!(
            keys.relabel(Scope::Global, "<ctrl-a>").as_deref(),
            Some("ctrl-a")
        );
    }

    #[test]
    fn problems_name_a_fix_and_leave_the_default() {
        let (keys, problems) = load(
            "table:\n  delet: x\n  edit: ctrl-\n  restart: y\n  logs: g g\n\
             detail:\n  delete: x\n",
        );
        let all = problems.join("\n");
        assert!(
            all.contains("unknown action `delet`; did you mean `delete`?"),
            "{all}"
        );
        assert!(
            all.contains("table.edit: cannot parse key \"ctrl-\""),
            "{all}"
        );
        assert!(
            all.contains("table.restart: `y` is already `yaml`"),
            "{all}"
        );
        assert!(all.contains("table.logs: only movement"), "{all}");
        assert!(all.contains("it belongs under `table:`"), "{all}");
        assert_eq!(problems.len(), 5, "{all}");
        assert_eq!(keys.first(Scope::Table, "restart").as_deref(), Some("r"));
    }

    #[test]
    fn global_entries_reach_every_scope_and_sequences_reach_the_trie() {
        let (keys, problems) = load("global:\n  nav.down: ctrl-j\ntable:\n  nav.top: b b\n");
        assert!(problems.is_empty(), "{problems:?}");
        let map = keys.table_keymap();
        assert_eq!(map.lookup(&[k("b")]), k9rs_tui::keymap::Lookup::Pending);
        assert_eq!(keys.press(Scope::Xray, "", k("ctrl-j")).key, k("down"));
        assert_eq!(keys.press(Scope::Detail, "", k("ctrl-j")).key, k("down"));
    }

    #[test]
    fn emacs_preset() {
        let keys = Keys::new(Preset::Emacs);
        let p = keys.press(Scope::Table, "pods", k("ctrl-p"));
        assert_eq!(p.key, k("up"));
        assert_eq!(keys.press(Scope::Table, "pods", k("ctrl-s")).key, k("/"));
        assert_eq!(
            keys.press(Scope::Table, "pods", k("alt-x")).key,
            k("ctrl-p")
        );
        assert_eq!(
            keys.press(Scope::Table, "pods", k("alt-n")).key,
            k("ctrl-n")
        );
        // The preset is consistent: nothing it moves clashes.
        for (i, e) in keys.entries.iter().enumerate().filter(|(_, e)| e.changed()) {
            let before = e.default.clone();
            assert!(
                keys.clash(i, &before).is_none(),
                "{} {:?}",
                e.id,
                keys.clash(i, &before)
            );
        }
    }

    #[test]
    fn defaults_change_nothing() {
        for preset in [Preset::K9s, Preset::Vim] {
            let keys = Keys::new(preset);
            for key in ["y", "s", "ctrl-d", "ctrl-p", "j", "g", "esc"] {
                let p = keys.press(Scope::Table, "pods", k(key));
                assert_eq!(p, Press::plain(k(key)), "{key}");
            }
        }
    }

    #[test]
    fn tab_and_pane_keys_are_free_in_every_view_and_preset() {
        for preset in [Preset::K9s, Preset::Vim, Preset::Emacs] {
            let keys = Keys::new(preset);
            let ours = keys
                .entries
                .iter()
                .filter(|e| e.id.starts_with("tab.") || e.id.starts_with("pane."));
            for a in ours {
                assert!(!a.keys.is_empty(), "{}", a.id);
                for b in keys.entries.iter().filter(|b| b.id != a.id) {
                    let clash = a
                        .keys
                        .iter()
                        .any(|s| b.keys.iter().any(|t| t.keys().first() == s.keys().first()));
                    assert!(
                        !clash,
                        "{preset:?}: {} and {} ({})",
                        a.id,
                        b.id,
                        b.scope.name()
                    );
                }
            }
        }
    }

    #[test]
    fn keymap_yaml_takes_a_tab_key_without_unbinding_it_first() {
        let mut file = KeymapFile::default();
        file.global
            .insert("help".into(), Some(KeyList::One("f5".into())));
        let (keys, problems) = Keys::load(Preset::K9s, &file);
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(keys.first(Scope::Global, "help").as_deref(), Some("f5"));
        assert_eq!(keys.first(Scope::Global, "tab.go_5"), None);
        assert_eq!(keys.first(Scope::Global, "tab.go_4").as_deref(), Some("f4"));
        // Tab numbers that do not exist yet stay free for hot keys.
        let keys = Keys::default();
        for list in [keys.all_view_keys(), keys.builtin_keys()] {
            let has = |key: &str| list.iter().any(|k| k.eq_ignore_ascii_case(key));
            assert!(!has("f1") && has("alt-t"), "{list:?}");
        }
    }

    /// Keys added after v0.1.0 (why, timeline, Flux and Argo CD) give way to a
    /// `keymap.yaml` that already used them, as the tab keys do; elsewhere
    /// they keep them.
    #[test]
    fn keymap_yaml_takes_the_newer_table_keys_without_unbinding_them() {
        let (keys, problems) =
            load("table:\n  yaml: shift-z\n  logs: shift-t\nlogs:\n  logs.follow: shift-y\n");
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(keys.first(Scope::Table, "yaml").as_deref(), Some("shift-z"));
        assert_eq!(keys.first(Scope::Table, "sync"), None);
        assert_eq!(keys.first(Scope::Table, "table.timeline"), None);
        // A key moved in another view takes nothing from the table.
        assert_eq!(
            keys.first(Scope::Table, "table.why").as_deref(),
            Some("shift-y")
        );
    }

    #[test]
    fn every_fixed_default_parses() {
        for list in [GLOBAL, TABLE, DETAIL, LOGS, XRAY, PANELS] {
            for (id, keys) in list {
                assert_eq!(specs(keys).len(), keys.len(), "{id}");
            }
        }
    }

    /// The Flux and Argo CD keys (ADR-0012) are built in on their kinds only, so that
    /// plugins keep Shift-R and Shift-Z on every other kind.
    #[test]
    fn gitops_keys_are_built_in_on_their_kinds_only() {
        let keys = Keys::default();
        let parsed = |list: Vec<String>| -> Vec<Key> {
            list.iter()
                .filter_map(|s| s.parse::<KeySpec>().ok().as_ref().and_then(single))
                .collect()
        };
        let builtin = parsed(keys.builtin_keys());
        let every_view = parsed(keys.all_view_keys());
        for key in ["shift-r", "shift-z"] {
            assert!(!builtin.contains(&k(key)), "{key}: {builtin:?}");
            // Hot keys work in every view, so they still may not take them.
            assert!(every_view.contains(&k(key)), "{key}");
        }
        for key in ["r", "s"] {
            assert!(builtin.contains(&k(key)), "{key}");
        }
        let kind_keys = keys.kind_keys();
        let of = |key: &str| {
            kind_keys
                .iter()
                .find(|(held, _)| *held == k(key))
                .map(|(_, kinds)| kinds.clone())
                .unwrap_or_default()
        };
        let reconcile = of("shift-r");
        for kind in [
            "helmreleases",
            "resourcesetinputproviders",
            "fluxinstances",
            "applications",
        ] {
            assert!(reconcile.iter().any(|r| r == kind), "{kind}: {reconcile:?}");
        }
        assert!(!reconcile.iter().any(|r| r == "kustomizations"));
        assert_eq!(of("shift-z"), ["applications"]);
        // `r` and `s` were built-in keys before: no plugin may take them.
        assert_eq!(kind_keys.len(), 2, "{kind_keys:?}");
        assert_eq!(keys.held(Scope::Table, "force_reconcile"), [k("shift-r")]);
        assert_eq!(
            keys.press(Scope::Table, "kustomizations", k("r")),
            Press::plain(k("r"))
        );
    }
}
