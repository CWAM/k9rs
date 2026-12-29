//! The key bindings of table views.

use std::collections::HashMap;

use k9rs_core::Key;
use k9rs_tui::keymap::{Preset, ids, normalize};
use k9rs_tui::{KeySpec, Keymap};

// ------------------------------------------------------------------- keymap

/// The key bindings of table views: the k9s preset minus the bindings that
/// would shadow action keys (`ctrl-d` is *delete* in k9s, not half-page-down;
/// `l` is *logs*, not "right").
pub fn table_keymap() -> Keymap {
    table_keymap_for(Preset::K9s)
}

/// [`table_keymap`] for a `k9rs.keymap` preset.
pub fn table_keymap_for(preset: Preset) -> Keymap {
    let mut over: HashMap<String, Vec<KeySpec>> = HashMap::new();
    over.insert(ids::HALF_DOWN.to_owned(), Vec::new());
    // `w` warps to the row's namespace; wide columns are `ctrl-w`, as in k9s.
    for (id, key) in [
        (ids::RIGHT, "right"),
        (ids::LEFT, "left"),
        (ids::TOGGLE_WIDE, "ctrl-w"),
    ] {
        if let Ok(spec) = key.parse() {
            over.insert(id.to_owned(), vec![spec]);
        }
    }
    Keymap::preset(preset).with_overrides(&over).0
}

pub(crate) fn single_key(spec: &str) -> Option<Key> {
    let spec: KeySpec = spec.parse().ok()?;
    match spec.keys() {
        [k] => Some(normalize(*k)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_resources::actions::ACTIONS;

    #[test]
    fn the_vim_preset_needs_two_gs_for_the_top() {
        let g = [Key::new(k9rs_core::KeyCode::Char('g'))];
        assert_eq!(
            table_keymap_for(Preset::Vim).lookup(&g),
            k9rs_tui::keymap::Lookup::Pending
        );
        assert!(matches!(
            table_keymap().lookup(&g),
            k9rs_tui::keymap::Lookup::Action(_)
        ));
    }

    #[test]
    fn every_action_key_parses_and_is_free_in_the_table_keymap() {
        let m = table_keymap();
        for a in ACTIONS {
            for k in a.default_keys {
                let key = single_key(k).unwrap_or_else(|| panic!("{} key {k}", a.id));
                // Keys the table keymap binds never reach the controller.
                assert_eq!(
                    m.lookup(&[key]),
                    k9rs_tui::keymap::Lookup::None,
                    "{} ({k}) is bound in the table keymap",
                    a.id
                );
            }
        }
        assert_eq!(
            single_key("shift-f"),
            Some(Key::new(k9rs_core::KeyCode::Char('F')))
        );
    }
}
