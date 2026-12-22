//! `hotkeys.yaml`: a shortcut that runs a `:command` (k9s hot keys).

use k9rs_config::k9s::HotKeys;
use k9rs_core::{Key, KeyCode};
use k9rs_tui::keymap::normalize;

use crate::actions::single_key;

/// Keys the views and the root handle that are in no keymap or action table.
const VIEW_KEYS: &[&str] = &[
    ":", "/", "?", "q", "esc", "enter", "tab", "[", "]", "space", "ctrl-p", "ctrl-s", "shift-h",
    "shift-x", "a", "c", "f", "m", "p", "s", "t", "v", "w", "x", "shift-d", "shift-j", "shift-l",
    "shift-p", "shift-t", "|", "shift-e", "ctrl-n",
];

/// One usable hot key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    /// Name in the file.
    pub name: String,
    /// The key.
    pub key: Key,
    /// The shortcut as written.
    pub short_cut: String,
    /// Help text.
    pub description: String,
    /// Command, without the leading `:`.
    pub command: String,
    /// Keep the views below (else the command's view is the only one).
    pub keep_history: bool,
}

/// The hot keys in effect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hotkeys(Vec<Hotkey>);

/// Parse a k9s shortcut name. `Shift-0` … `Shift-9` are the US-layout
/// symbols a terminal sends for them, as in k9s.
fn parse_key(short_cut: &str) -> Option<Key> {
    const SHIFTED: [char; 10] = [')', '!', '@', '#', '$', '%', '^', '&', '*', '('];
    let lower = short_cut.trim().to_ascii_lowercase();
    if let Some(d) = lower
        .strip_prefix("shift-")
        .filter(|d| d.len() == 1)
        .and_then(|d| d.parse::<usize>().ok())
    {
        return Some(Key::new(KeyCode::Char(SHIFTED[d])));
    }
    let parsed = k9rs_plugin::key::parse_shortcut(short_cut).ok()?;
    single_key(parsed.as_str())
}

impl Hotkeys {
    /// Load the configured keys. A key that is already `taken` (built in or a
    /// plugin's) needs `override: true`; every rejected entry is described in
    /// the second value.
    pub fn new(config: &HotKeys, taken: &[String]) -> (Self, Vec<String>) {
        let taken: Vec<Key> = taken
            .iter()
            .map(String::as_str)
            .chain(VIEW_KEYS.iter().copied())
            .filter_map(parse_key)
            .collect();
        let mut keys: Vec<Hotkey> = Vec::new();
        let mut problems = Vec::new();
        for (name, h) in &config.hot_keys {
            let reject = |why: &str| format!("{name} ({}): {why}", h.short_cut);
            let Some(key) = parse_key(&h.short_cut) else {
                problems.push(reject("unknown key"));
                continue;
            };
            let command = h.command.trim().trim_start_matches(':').to_owned();
            if command.is_empty() {
                problems.push(reject("no command"));
            } else if key.ctrl && key.code == KeyCode::Char('c') {
                problems.push(reject("ctrl-c always quits"));
            } else if let Some(other) = keys.iter().find(|k| k.key == key) {
                problems.push(reject(&format!("same key as {}", other.name)));
            } else if !h.override_ && taken.contains(&key) {
                problems.push(reject("key is taken; set override: true"));
            } else {
                keys.push(Hotkey {
                    name: name.clone(),
                    key,
                    short_cut: h.short_cut.clone(),
                    description: h.description.clone(),
                    command,
                    keep_history: h.keep_history,
                });
            }
        }
        (Self(keys), problems)
    }

    /// The hot key on `key`.
    pub fn get(&self, key: Key) -> Option<&Hotkey> {
        let key = normalize(key);
        self.0.iter().find(|h| h.key == key)
    }

    /// All hot keys, by name.
    pub fn iter(&self) -> impl Iterator<Item = &Hotkey> {
        self.0.iter()
    }
}

/// Fill in `$NAME`, `$NAMESPACE`, `$CONTEXT` and `$CLUSTER` of a command.
pub fn substitute(command: &str, values: &[(&str, &str)]) -> String {
    // Longest names first, so `$NAME` does not eat `$NAMESPACE`.
    let mut values = values.to_vec();
    values.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    values.iter().fold(command.to_owned(), |c, (k, v)| {
        c.replace(&format!("${k}"), v)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_config::k9s::HotKey;

    fn hot(short_cut: &str, override_: bool) -> HotKey {
        HotKey {
            short_cut: short_cut.into(),
            override_,
            command: ":pods".into(),
            ..HotKey::default()
        }
    }

    #[test]
    fn taken_keys_need_override() {
        let config = HotKeys {
            hot_keys: [
                ("a", hot("Shift-0", false)),
                ("b", hot("Ctrl-L", false)),
                ("c", hot("Ctrl-D", true)),
                ("d", hot("Ctrl-D", true)),
                ("e", hot("nope-x", false)),
            ]
            .map(|(n, h)| (n.to_owned(), h))
            .into(),
        };
        let taken = ["ctrl-l".to_owned(), "ctrl-d".to_owned()];
        let (keys, problems) = Hotkeys::new(&config, &taken);
        let names: Vec<_> = keys.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["a", "c"]);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert_eq!(
            keys.get(Key::new(KeyCode::Char(')')))
                .expect("shift-0")
                .command,
            "pods"
        );
    }

    #[test]
    fn keys_the_views_handle_themselves_need_override() {
        for short_cut in ["Shift-E", "Shift-D", "t", "Ctrl-N"] {
            let config = HotKeys {
                hot_keys: [("x".to_owned(), hot(short_cut, false))].into(),
            };
            let (keys, problems) = Hotkeys::new(&config, &[]);
            assert_eq!((keys.iter().count(), problems.len()), (0, 1), "{short_cut}");
        }
    }

    #[test]
    fn variables() {
        let c = substitute(
            "pods $NAMESPACE /$NAME",
            &[("NAME", "web"), ("NAMESPACE", "d")],
        );
        assert_eq!(c, "pods d /web");
    }
}
