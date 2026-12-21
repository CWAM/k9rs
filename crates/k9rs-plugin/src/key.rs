//! Shortcut (`shortCut:`) parsing and canonicalisation.
//!
//! Names follow the k9s/tcell key names (`Shift-L`, `Ctrl-T`, `F5`, `space`).
//! Spellings that k9s itself would reject (for example `Ctrl-s` or a bare `S`)
//! are accepted and canonicalised, and flagged via [`Shortcut::k9s_accepts`].

use std::fmt;

/// Why a shortcut cannot be bound.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum KeyError {
    /// The shortcut is empty.
    #[error("empty shortcut")]
    Empty,
    /// Alt/Meta-style modifiers have no k9s key names.
    #[error("unsupported modifier in {0:?}; only Ctrl- and Shift- are bindable")]
    Modifier(String),
    /// The key name is not one k9s knows.
    #[error("unknown key {0:?}")]
    Unknown(String),
    /// The key is spelled with a name that denotes another key.
    #[error("{0:?} is the same key as {1:?}; use that name")]
    Synonym(String, &'static str),
}

/// A shortcut in canonical form.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Shortcut {
    canonical: String,
    k9s_accepts: bool,
}

impl Shortcut {
    /// Canonical key name, e.g. `Shift-L`.
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Whether k9s itself accepts the spelling as written.
    pub fn k9s_accepts(&self) -> bool {
        self.k9s_accepts
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Modifier {
    Ctrl,
    Shift,
}

/// Parse and canonicalise a shortcut such as `shift-l`, `Ctrl-T` or `F5`.
///
/// # Errors
///
/// Returns [`KeyError`] for empty, unknown, Alt/Meta or synonym spellings.
pub fn parse_shortcut(raw: &str) -> Result<Shortcut, KeyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(KeyError::Empty);
    }
    let (modifier, base) = match trimmed.split_once('-') {
        Some((m, rest)) if m.eq_ignore_ascii_case("ctrl") => (Some(Modifier::Ctrl), rest),
        Some((m, rest)) if m.eq_ignore_ascii_case("shift") => (Some(Modifier::Shift), rest),
        Some((m, _))
            if ["alt", "meta", "opt", "option", "cmd", "super"]
                .iter()
                .any(|x| m.eq_ignore_ascii_case(x)) =>
        {
            return Err(KeyError::Modifier(trimmed.to_owned()));
        }
        _ => (None, trimmed),
    };
    let canonical = canonical_base(base, modifier, trimmed)?;
    Ok(Shortcut {
        k9s_accepts: canonical == trimmed,
        canonical,
    })
}

fn canonical_base(base: &str, modifier: Option<Modifier>, whole: &str) -> Result<String, KeyError> {
    let mut chars = base.chars();
    let single = match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    };
    let unknown = || KeyError::Unknown(whole.to_owned());
    match (modifier, single) {
        (Some(Modifier::Ctrl), Some(c)) if c.is_ascii_alphabetic() => {
            match c.to_ascii_uppercase() {
                'H' => Err(KeyError::Synonym("Ctrl-H".into(), "Backspace")),
                'I' => Err(KeyError::Synonym("Ctrl-I".into(), "Tab")),
                'M' => Err(KeyError::Synonym("Ctrl-M".into(), "Enter")),
                u => Ok(format!("Ctrl-{u}")),
            }
        }
        (Some(Modifier::Shift), Some(c)) if c.is_ascii_alphanumeric() => {
            Ok(format!("Shift-{}", c.to_ascii_uppercase()))
        }
        (None, Some(c)) if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '?' || c == '/' => {
            Ok(c.to_string())
        }
        // k9s has no bare uppercase names; `S` means `Shift-S` for us.
        (None, Some(c)) if c.is_ascii_uppercase() => Ok(format!("Shift-{c}")),
        _ => named(base, modifier).ok_or_else(unknown),
    }
}

fn named(base: &str, modifier: Option<Modifier>) -> Option<String> {
    let lower = base.to_ascii_lowercase();
    let plain = match modifier {
        None => match lower.as_str() {
            "space" => Some("space"),
            "esc" | "escape" => Some("Esc"),
            "enter" => Some("Enter"),
            "tab" => Some("Tab"),
            "backspace" => Some("Backspace"),
            "delete" | "del" => Some("Delete"),
            "insert" => Some("Insert"),
            "home" => Some("Home"),
            "end" => Some("End"),
            "pgup" => Some("PgUp"),
            "pgdn" => Some("PgDn"),
            "up" => Some("Up"),
            "down" => Some("Down"),
            "left" => Some("Left"),
            "right" => Some("Right"),
            _ => None,
        },
        Some(Modifier::Ctrl) if lower == "space" => Some("Ctrl-Space"),
        Some(Modifier::Shift) if lower == "tab" => Some("Backtab"),
        _ => None,
    };
    if let Some(p) = plain {
        return Some(p.to_owned());
    }
    let function_key = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok());
    match function_key {
        Some(n) if modifier.is_none() && (1..=64).contains(&n) => Some(format!("F{n}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canon(s: &str) -> String {
        parse_shortcut(s).unwrap().as_str().to_owned()
    }

    #[test]
    fn canonical_k9s_names_are_accepted_as_written() {
        for s in [
            "Shift-L",
            "Ctrl-T",
            "d",
            "0",
            "Shift-1",
            "?",
            "/",
            "F5",
            "space",
            "Ctrl-Space",
        ] {
            let k = parse_shortcut(s).unwrap();
            assert_eq!(k.as_str(), s, "{s}");
            assert!(k.k9s_accepts(), "{s}");
        }
    }

    #[test]
    fn lenient_spellings_are_canonicalised_and_flagged() {
        let k = parse_shortcut("ctrl-s").unwrap();
        assert_eq!(k.as_str(), "Ctrl-S");
        assert!(!k.k9s_accepts());
        assert_eq!(canon("shift-h"), "Shift-H");
        assert_eq!(canon("S"), "Shift-S");
        assert!(!parse_shortcut("S").unwrap().k9s_accepts());
        assert_eq!(canon("f7"), "F7");
        assert_eq!(canon("shift-tab"), "Backtab");
    }

    #[test]
    fn rejects_unbindable_keys() {
        assert_eq!(parse_shortcut("  "), Err(KeyError::Empty));
        assert!(matches!(
            parse_shortcut("Alt-x"),
            Err(KeyError::Modifier(_))
        ));
        assert!(matches!(
            parse_shortcut("Ctrl-Shift-a"),
            Err(KeyError::Unknown(_))
        ));
        assert!(matches!(parse_shortcut("F65"), Err(KeyError::Unknown(_))));
        assert!(matches!(
            parse_shortcut("Ctrl-H"),
            Err(KeyError::Synonym(_, "Backspace"))
        ));
        assert!(matches!(parse_shortcut("fred"), Err(KeyError::Unknown(_))));
    }
}
