//! Key sequences → named action ids, via a trie.
//!
//! Components never hard-code keys: they ask a [`Keymap`] "what does this
//! sequence mean?" and get an action id from [`ids`]. Bindings come from a
//! [`Preset`] plus user overrides, parsed from strings such as `"ctrl-d"`,
//! `"shift-n"` or the two-key sequence `"g g"`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;

use k9rs_core::{Key, KeyCode};

/// Well-known action ids.
pub mod ids {
    /// Move the cursor up one row.
    pub const UP: &str = "nav.up";
    /// Move the cursor down one row.
    pub const DOWN: &str = "nav.down";
    /// Jump to the first row.
    pub const TOP: &str = "nav.top";
    /// Jump to the last row.
    pub const BOTTOM: &str = "nav.bottom";
    /// Page up.
    pub const PAGE_UP: &str = "nav.page_up";
    /// Page down.
    pub const PAGE_DOWN: &str = "nav.page_down";
    /// Half page up.
    pub const HALF_UP: &str = "nav.half_up";
    /// Half page down.
    pub const HALF_DOWN: &str = "nav.half_down";
    /// Scroll left (detail view, no-wrap mode).
    pub const LEFT: &str = "nav.left";
    /// Scroll right (detail view, no-wrap mode).
    pub const RIGHT: &str = "nav.right";
    /// Toggle the mark on the selected row.
    pub const MARK: &str = "table.mark";
    /// Mark the range between the last mark and the cursor.
    pub const MARK_RANGE: &str = "table.mark_range";
    /// Clear all marks.
    pub const MARK_CLEAR: &str = "table.mark_clear";
    /// Wide columns in a table; line wrap in a detail view.
    pub const TOGGLE_WIDE: &str = "view.toggle_wide";
    /// Sort by the NAME column.
    pub const SORT_NAME: &str = "table.sort_name";
    /// Sort by the AGE column.
    pub const SORT_AGE: &str = "table.sort_age";
    /// Sort by the STATUS column.
    pub const SORT_STATUS: &str = "table.sort_status";
    /// Sort by the selected column; repeating flips the direction (k9s `shift-o`).
    pub const SORT_SELECTED: &str = "table.sort_selected";
    /// Move the column selection one visible column left, wrapping (k9s `shift-left`).
    pub const COLUMN_PREV: &str = "table.column_prev";
    /// Move the column selection one visible column right, wrapping (k9s `shift-right`).
    pub const COLUMN_NEXT: &str = "table.column_next";
    /// Hide or show completed pods.
    pub const HIDE_COMPLETED: &str = "table.hide_completed";
    /// Show only rows that are not healthy (k9s `ctrl-z`).
    pub const FAULTS: &str = "table.faults";
    /// Drill down into the selected row.
    pub const ENTER: &str = "table.enter";
    /// Open the `:` command prompt.
    pub const COMMAND: &str = "prompt.command";
    /// Open the `/` filter prompt (a search in detail views).
    pub const FILTER: &str = "prompt.filter";
    /// Go back / clear filter.
    pub const BACK: &str = "view.back";
    /// Next search match.
    pub const SEARCH_NEXT: &str = "search.next";
    /// Previous search match.
    pub const SEARCH_PREV: &str = "search.prev";
}

/// Normalise a key for lookup: characters carry their own case, so `shift` is dropped.
pub fn normalize(mut key: Key) -> Key {
    if matches!(key.code, KeyCode::Char(_)) {
        key.shift = false;
    }
    key
}

/// A key sequence: one chord (`"ctrl-d"`) or several (`"g g"`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeySpec(Vec<Key>);

impl KeySpec {
    /// The keys of the sequence.
    pub fn keys(&self) -> &[Key] {
        &self.0
    }
}

/// Why a key string could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid key `{0}`")]
pub struct ParseKeyError(pub String);

fn parse_key(tok: &str) -> Result<Key, ParseKeyError> {
    let err = || ParseKeyError(tok.to_owned());
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    let mut rest = tok;
    loop {
        let lower = rest.to_ascii_lowercase();
        if lower.len() > 5 && lower.starts_with("ctrl-") {
            ctrl = true;
        } else if lower.len() > 4 && lower.starts_with("alt-") {
            alt = true;
        } else if lower.len() > 6 && lower.starts_with("shift-") {
            shift = true;
        } else {
            break;
        }
        rest = &rest[rest.find('-').map_or(0, |i| i + 1)..];
    }
    let code = match rest.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        f if f.len() > 1 && f.starts_with('f') && f[1..].chars().all(|c| c.is_ascii_digit()) => {
            KeyCode::F(f[1..].parse().map_err(|_| err())?)
        }
        _ => {
            let mut chars = rest.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => KeyCode::Char(c),
                _ => return Err(err()),
            }
        }
    };
    let mut key = Key {
        code,
        ctrl,
        alt,
        shift,
    };
    if let KeyCode::Char(c) = key.code {
        if shift {
            key.code = KeyCode::Char(c.to_uppercase().next().unwrap_or(c));
        }
        if ctrl {
            key.code = KeyCode::Char(c.to_ascii_lowercase());
        }
    }
    Ok(normalize(key))
}

impl FromStr for KeySpec {
    type Err = ParseKeyError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let keys: Result<Vec<_>, _> = s.split_whitespace().map(parse_key).collect();
        let keys = keys?;
        if keys.is_empty() {
            return Err(ParseKeyError(s.to_owned()));
        }
        Ok(Self(keys))
    }
}

fn key_name(k: &Key) -> String {
    let base = match k.code {
        KeyCode::Char(' ') => "space".to_owned(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "enter".into(),
        KeyCode::Esc => "esc".into(),
        KeyCode::Tab => "tab".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::F(n) => format!("f{n}"),
    };
    let mut out = String::new();
    if k.ctrl {
        out.push_str("ctrl-");
    }
    if k.alt {
        out.push_str("alt-");
    }
    if k.shift {
        out.push_str("shift-");
    }
    out + &base
}

impl fmt::Display for KeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<_> = self.0.iter().map(key_name).collect();
        f.write_str(&parts.join(" "))
    }
}

/// Built-in binding sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Preset {
    /// k9s-compatible bindings (default).
    #[default]
    K9s,
    /// k9s plus vim-style `g g`, `ctrl-d`/`ctrl-u`.
    Vim,
    /// k9s with emacs movement and search. The tries are the k9s ones: what
    /// emacs moves are whole actions, which the application's key table owns.
    Emacs,
}

/// Which kind of view a keymap is for. Some keys mean different things per view
/// (`N` sorts by name in a table but is "previous match" in a detail view), so
/// each view type gets its own trie built from the same preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Context {
    /// Resource tables (default).
    #[default]
    Table,
    /// Text viewers (YAML, describe, logs).
    Detail,
}

const TABLE_ONLY: &[&str] = &[
    ids::MARK,
    ids::MARK_RANGE,
    ids::MARK_CLEAR,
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
const DETAIL_ONLY: &[&str] = &[ids::SEARCH_NEXT, ids::SEARCH_PREV];

/// A binding that could not be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The rejected sequence.
    pub sequence: String,
    /// The action it was meant for.
    pub action: String,
    /// The action it collides with (identical sequence, or a prefix relationship).
    pub existing: String,
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "key `{}` for `{}` conflicts with `{}`",
            self.sequence, self.action, self.existing
        )
    }
}

#[derive(Debug, Default, Clone)]
struct Node {
    children: HashMap<Key, Node>,
    action: Option<String>,
}

impl Node {
    /// Any action in this subtree (used to name the colliding binding).
    fn any_action(&self) -> Option<&str> {
        self.action
            .as_deref()
            .or_else(|| self.children.values().find_map(Node::any_action))
    }
}

/// Result of looking up a key sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// Not bound.
    None,
    /// A proper prefix of a longer binding; wait for more keys.
    Pending,
    /// Bound to this action id.
    Action(String),
}

/// A trie of key sequences.
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    bindings: BTreeMap<String, Vec<KeySpec>>,
    root: Node,
}

fn preset_bindings(preset: Preset, ctx: Context) -> Vec<(&'static str, Vec<&'static str>)> {
    use ids::{
        BACK, BOTTOM, COMMAND, DOWN, ENTER, FILTER, HALF_DOWN, HALF_UP, HIDE_COMPLETED, LEFT, MARK,
        MARK_CLEAR, MARK_RANGE, PAGE_DOWN, PAGE_UP, RIGHT, SEARCH_NEXT, SEARCH_PREV, SORT_AGE,
        SORT_NAME, SORT_STATUS, TOGGLE_WIDE, TOP, UP,
    };
    let mut v = vec![
        (UP, vec!["up", "k"]),
        (DOWN, vec!["down", "j"]),
        (HIDE_COMPLETED, vec!["shift-h"]),
        (ids::FAULTS, vec!["ctrl-z"]),
        (LEFT, vec!["left", "h"]),
        (RIGHT, vec!["right", "l"]),
        (TOP, vec!["g", "home"]),
        (BOTTOM, vec!["G", "end"]),
        (PAGE_UP, vec!["pageup", "ctrl-b"]),
        (PAGE_DOWN, vec!["pagedown", "ctrl-f"]),
        (MARK, vec!["space"]),
        (MARK_RANGE, vec!["ctrl-space"]),
        (MARK_CLEAR, vec!["ctrl-\\"]),
        (TOGGLE_WIDE, vec!["w", "ctrl-w"]),
        (SORT_NAME, vec!["shift-n"]),
        (SORT_AGE, vec!["shift-a"]),
        (SORT_STATUS, vec!["shift-s"]),
        (ids::SORT_SELECTED, vec!["shift-o"]),
        (ids::COLUMN_PREV, vec!["shift-left"]),
        (ids::COLUMN_NEXT, vec!["shift-right"]),
        (ENTER, vec!["enter"]),
        (COMMAND, vec![":"]),
        (FILTER, vec!["/"]),
        (BACK, vec!["esc"]),
        (SEARCH_NEXT, vec!["n"]),
        (SEARCH_PREV, vec!["N"]),
    ];
    if preset == Preset::Vim {
        for (id, keys) in &mut v {
            if *id == TOP {
                *keys = vec!["g g", "home"];
            }
        }
    }
    v.push((HALF_UP, vec!["ctrl-u"]));
    v.push((HALF_DOWN, vec!["ctrl-d"]));
    let skip = match ctx {
        Context::Table => DETAIL_ONLY,
        Context::Detail => TABLE_ONLY,
    };
    v.retain(|(id, _)| !skip.contains(id));
    v
}

impl Keymap {
    /// The default (k9s) bindings for tables.
    pub fn k9s() -> Self {
        Self::preset(Preset::K9s)
    }

    /// The default (k9s) bindings for detail views.
    pub fn detail() -> Self {
        Self::preset_for(Preset::K9s, Context::Detail)
    }

    /// A table-context preset.
    pub fn preset(preset: Preset) -> Self {
        Self::preset_for(preset, Context::Table)
    }

    /// A preset for a view type. Presets are conflict-free (covered by a test).
    pub fn preset_for(preset: Preset, ctx: Context) -> Self {
        let bindings = preset_bindings(preset, ctx)
            .into_iter()
            .map(|(id, keys)| {
                (
                    id.to_owned(),
                    keys.iter().filter_map(|k| k.parse().ok()).collect(),
                )
            })
            .collect();
        Self::build(&bindings).0
    }

    /// Replace the bindings of every action in `overrides` (an empty list unbinds
    /// the action). Conflicting overrides are skipped and reported.
    pub fn with_overrides(
        &self,
        overrides: &HashMap<String, Vec<KeySpec>>,
    ) -> (Self, Vec<Conflict>) {
        let mut bindings = self.bindings.clone();
        // Apply in a stable order so conflict reports are deterministic.
        let sorted: BTreeMap<_, _> = overrides.iter().collect();
        for (id, specs) in sorted {
            bindings.insert(id.clone(), specs.clone());
        }
        Self::build(&bindings)
    }

    /// Convenience: parse string overrides, returning parse errors as strings.
    pub fn with_string_overrides(
        &self,
        overrides: &HashMap<String, Vec<String>>,
    ) -> Result<(Self, Vec<Conflict>), ParseKeyError> {
        let mut parsed = HashMap::new();
        for (id, keys) in overrides {
            let specs: Result<Vec<KeySpec>, _> = keys.iter().map(|k| k.parse()).collect();
            parsed.insert(id.clone(), specs?);
        }
        Ok(self.with_overrides(&parsed))
    }

    fn build(bindings: &BTreeMap<String, Vec<KeySpec>>) -> (Self, Vec<Conflict>) {
        let mut root = Node::default();
        let mut conflicts = Vec::new();
        let mut kept: BTreeMap<String, Vec<KeySpec>> = BTreeMap::new();
        for (id, specs) in bindings {
            kept.entry(id.clone()).or_default();
            for spec in specs {
                match insert(&mut root, spec.keys(), id) {
                    Ok(()) => kept.entry(id.clone()).or_default().push(spec.clone()),
                    Err(existing) => conflicts.push(Conflict {
                        sequence: spec.to_string(),
                        action: id.clone(),
                        existing,
                    }),
                }
            }
        }
        (
            Self {
                bindings: kept,
                root,
            },
            conflicts,
        )
    }

    /// Look up a full sequence.
    pub fn lookup(&self, seq: &[Key]) -> Lookup {
        let mut node = &self.root;
        for k in seq {
            match node.children.get(&normalize(*k)) {
                Some(n) => node = n,
                None => return Lookup::None,
            }
        }
        match (&node.action, node.children.is_empty()) {
            (Some(a), _) => Lookup::Action(a.clone()),
            (None, false) => Lookup::Pending,
            (None, true) => Lookup::None,
        }
    }

    /// Every bound sequence, canonical text (`ctrl-d`, `g g`), sorted.
    pub fn bound_keys(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .bindings
            .values()
            .flatten()
            .map(ToString::to_string)
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// The sequences bound to an action.
    pub fn keys_for(&self, action: &str) -> &[KeySpec] {
        self.bindings.get(action).map_or(&[], Vec::as_slice)
    }
}

fn insert(root: &mut Node, keys: &[Key], id: &str) -> Result<(), String> {
    // Check first so a failed insert leaves the trie untouched.
    let mut node = &*root;
    let mut diverged = false;
    for k in keys {
        let Some(n) = node.children.get(k) else {
            diverged = true;
            break;
        };
        if let Some(a) = &n.action {
            // An existing binding is a prefix of (or equal to) the new one.
            return Err(a.clone());
        }
        node = n;
    }
    if !diverged && let Some(a) = node.any_action() {
        // The new sequence is a prefix of an existing one.
        return Err(a.to_owned());
    }
    let mut node = root;
    for k in keys {
        node = node.children.entry(*k).or_default();
    }
    node.action = Some(id.to_owned());
    Ok(())
}

/// Stateful multi-key matcher: feed it keys one at a time.
#[derive(Debug, Default, Clone)]
pub struct KeyMatcher {
    pending: Vec<Key>,
}

impl KeyMatcher {
    /// A matcher with no pending keys.
    pub fn new() -> Self {
        Self::default()
    }

    /// True while waiting for the rest of a multi-key binding.
    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Forget any pending keys.
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// Feed one key. If the sequence so far is unbound, retry with the key alone
    /// (so `g x` does not swallow `x`).
    pub fn feed(&mut self, map: &Keymap, key: Key) -> Lookup {
        self.pending.push(key);
        match map.lookup(&self.pending) {
            Lookup::Pending => Lookup::Pending,
            Lookup::Action(a) => {
                self.pending.clear();
                Lookup::Action(a)
            }
            Lookup::None => {
                let retry = self.pending.len() > 1;
                self.pending.clear();
                if retry {
                    self.pending.push(key);
                    match map.lookup(&self.pending) {
                        Lookup::Pending => return Lookup::Pending,
                        Lookup::Action(a) => {
                            self.pending.clear();
                            return Lookup::Action(a);
                        }
                        Lookup::None => self.pending.clear(),
                    }
                }
                Lookup::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> KeySpec {
        s.parse().unwrap()
    }
    fn key(s: &str) -> Key {
        k(s).keys()[0]
    }

    #[test]
    fn parses_keys() {
        assert_eq!(key("ctrl-d"), Key::ctrl('d'));
        assert_eq!(key("shift-n").code, KeyCode::Char('N'));
        assert_eq!(key("N"), key("shift-n"));
        assert_eq!(key("space").code, KeyCode::Char(' '));
        assert_eq!(key("f5").code, KeyCode::F(5));
        assert_eq!(key("PageDown").code, KeyCode::PageDown);
        assert!(key("alt-x").alt);
        assert_eq!(k("g g").keys().len(), 2);
        assert_eq!(k("g g").to_string(), "g g");
        assert_eq!(k("ctrl-d").to_string(), "ctrl-d");
        assert!("".parse::<KeySpec>().is_err());
        assert!("ctrl-".parse::<KeySpec>().is_err());
        assert!("bogus".parse::<KeySpec>().is_err());
    }

    #[test]
    fn terminal_shift_char_matches() {
        let map = Keymap::k9s();
        // crossterm reports Shift+n as Char('N') with the shift flag.
        let mut press = Key::new(KeyCode::Char('N'));
        press.shift = true;
        assert_eq!(map.lookup(&[press]), Lookup::Action(ids::SORT_NAME.into()));
        assert_eq!(
            Keymap::detail().lookup(&[press]),
            Lookup::Action(ids::SEARCH_PREV.into())
        );
        let mut a = Key::new(KeyCode::Char('A'));
        a.shift = true;
        assert_eq!(map.lookup(&[a]), Lookup::Action(ids::SORT_AGE.into()));
    }

    #[test]
    fn presets_are_conflict_free() {
        for p in [Preset::K9s, Preset::Vim, Preset::Emacs] {
            for ctx in [Context::Table, Context::Detail] {
                let bindings: BTreeMap<_, _> = preset_bindings(p, ctx)
                    .into_iter()
                    .map(|(id, ks)| (id.to_owned(), ks.iter().map(|s| k(s)).collect()))
                    .collect();
                let (_, conflicts) = Keymap::build(&bindings);
                assert!(conflicts.is_empty(), "{p:?}/{ctx:?}: {conflicts:?}");
            }
        }
    }

    #[test]
    fn vim_preset_uses_gg() {
        let vim = Keymap::preset(Preset::Vim);
        let g = key("g");
        assert_eq!(vim.lookup(&[g]), Lookup::Pending);
        assert_eq!(vim.lookup(&[g, g]), Lookup::Action(ids::TOP.into()));
        assert_eq!(Keymap::k9s().lookup(&[g]), Lookup::Action(ids::TOP.into()));
    }

    #[test]
    fn matcher_multi_key_and_fallback() {
        let vim = Keymap::preset(Preset::Vim);
        let mut m = KeyMatcher::new();
        assert_eq!(m.feed(&vim, key("g")), Lookup::Pending);
        assert!(m.is_pending());
        assert_eq!(m.feed(&vim, key("g")), Lookup::Action(ids::TOP.into()));
        // `g j` : j is not swallowed.
        assert_eq!(m.feed(&vim, key("g")), Lookup::Pending);
        assert_eq!(m.feed(&vim, key("j")), Lookup::Action(ids::DOWN.into()));
        assert!(!m.is_pending());
        // unbound
        assert_eq!(m.feed(&vim, key("z")), Lookup::None);
    }

    #[test]
    fn overrides_replace_and_report_conflicts() {
        let base = Keymap::k9s();
        let mut o = HashMap::new();
        o.insert(ids::HALF_DOWN.to_owned(), vec![k("ctrl-j"), k("j")]); // `j` is DOWN
        o.insert(ids::TOP.to_owned(), vec![k("g g")]);
        let (map, conflicts) = base.with_overrides(&o);
        assert_eq!(
            map.lookup(&[key("ctrl-j")]),
            Lookup::Action(ids::HALF_DOWN.into())
        );
        assert_eq!(map.lookup(&[key("g")]), Lookup::Pending);
        assert_eq!(
            map.lookup(&[key("g"), key("g")]),
            Lookup::Action(ids::TOP.into())
        );
        // the original ctrl-d binding was replaced
        assert_eq!(map.lookup(&[key("ctrl-d")]), Lookup::None);
        // `j` stays DOWN; the conflicting override was reported
        assert_eq!(map.lookup(&[key("j")]), Lookup::Action(ids::DOWN.into()));
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].existing, ids::DOWN);
        assert!(conflicts[0].to_string().contains("conflicts"));
    }

    #[test]
    fn prefix_conflicts_both_ways() {
        let mut b = BTreeMap::new();
        b.insert("a".to_owned(), vec![k("g g")]);
        b.insert("b".to_owned(), vec![k("g")]);
        let (map, conflicts) = Keymap::build(&b);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            map.lookup(&[key("g"), key("g")]),
            Lookup::Action("a".into())
        );
        assert_eq!(map.lookup(&[key("g")]), Lookup::Pending);
    }

    #[test]
    fn string_overrides() {
        let mut o = HashMap::new();
        o.insert(ids::BACK.to_owned(), vec!["ctrl-q".to_owned()]);
        let (map, c) = Keymap::k9s().with_string_overrides(&o).unwrap();
        assert!(c.is_empty());
        assert_eq!(map.keys_for(ids::BACK).len(), 1);
        o.insert("x".into(), vec!["???".into()]);
        assert!(Keymap::k9s().with_string_overrides(&o).is_err());
    }
}
