//! Kubernetes label selectors (`-l` in the `/` filter box).
//!
//! Hand-rolled recursive-descent parser for the selector grammar that
//! `kubectl -l` accepts:
//!
//! ```text
//! selector    := requirement ( "," requirement )*
//! requirement := key ( "=" | "==" | "!=" ) value
//!              | key ( "in" | "notin" ) "(" value ( "," value )* ")"
//!              | key                       (key exists)
//!              | "!" key                   (key does not exist)
//! ```
//!
//! Whitespace is allowed around operators and inside value sets. A requirement
//! must be followed by a comma, whitespace or the end of input, so `app=web!x`
//! is an error instead of being read as two filters.
//!
//! Semantics follow Kubernetes: `!=` and `notin` match when the key is absent.

use std::collections::BTreeMap;
use std::fmt;

use crate::FilterError;

/// A parsed label selector: a conjunction (comma-separated AND) of requirements.
///
/// [`Display`](fmt::Display) renders the canonical Kubernetes form, which can be
/// sent as the `labelSelector` query parameter of a list call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LabelSelector {
    reqs: Vec<Requirement>,
}

/// One requirement of a selector. `negate` inverts the positive predicate.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Requirement {
    /// `key=value`, `key==value` (negate = false) or `key!=value` (negate = true).
    Equals {
        key: String,
        value: String,
        negate: bool,
    },
    /// `key in (a,b)` (negate = false) or `key notin (a,b)` (negate = true).
    In {
        key: String,
        values: Vec<String>,
        negate: bool,
    },
    /// `key` (negate = false) or `!key` (negate = true).
    Exists { key: String, negate: bool },
}

impl LabelSelector {
    /// Parse a complete selector. The whole input must be consumed.
    ///
    /// # Errors
    ///
    /// Returns a [`FilterError`] whose `position` is a byte offset into `input`.
    pub fn parse(input: &str) -> Result<Self, FilterError> {
        let (sel, end) = parse_at(input, 0)?;
        let rest = ws_end(input.as_bytes(), end);
        match input[rest..].chars().next() {
            None => Ok(sel),
            Some(c) => Err(err(rest, format!("unexpected '{c}' after label selector"))),
        }
    }

    /// Does a row with these labels satisfy every requirement?
    pub fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        self.reqs.iter().all(|r| r.matches(labels))
    }

    /// Number of requirements (AND-ed together).
    pub fn len(&self) -> usize {
        self.reqs.len()
    }

    /// `true` if at least one requirement compares a value (`=`, `==`, `!=` with a
    /// non-empty value, `in`, `notin`). A bare key (`nginx`) or `!key` is a valid selector too,
    /// but does not count: that is how k9s tells `app=web` from a plain word.
    pub fn has_value_requirement(&self) -> bool {
        self.reqs.iter().any(|r| match r {
            Requirement::Equals { value, .. } => !value.is_empty(),
            Requirement::In { .. } => true,
            Requirement::Exists { .. } => false,
        })
    }

    /// `true` if the selector has no requirements (it matches everything).
    pub fn is_empty(&self) -> bool {
        self.reqs.is_empty()
    }
}

impl Requirement {
    fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        let (positive, negate) = match self {
            Self::Equals { key, value, negate } => {
                (labels.get(key).is_some_and(|v| v == value), *negate)
            }
            Self::In {
                key,
                values,
                negate,
            } => (labels.get(key).is_some_and(|v| values.contains(v)), *negate),
            Self::Exists { key, negate } => (labels.contains_key(key), *negate),
        };
        positive != negate
    }
}

impl fmt::Display for LabelSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, req) in self.reqs.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            match req {
                Requirement::Equals { key, value, negate } => {
                    write!(f, "{key}{}{value}", if *negate { "!=" } else { "=" })?;
                }
                Requirement::In {
                    key,
                    values,
                    negate,
                } => {
                    write!(f, "{key} {} (", if *negate { "notin" } else { "in" })?;
                    for (j, v) in values.iter().enumerate() {
                        if j > 0 {
                            f.write_str(",")?;
                        }
                        f.write_str(v)?;
                    }
                    f.write_str(")")?;
                }
                Requirement::Exists { key, negate } => {
                    if *negate {
                        f.write_str("!")?;
                    }
                    f.write_str(key)?;
                }
            }
        }
        Ok(())
    }
}

/// Parse a selector starting at byte `start`. Returns the selector and the byte
/// offset where it ends (just after its last requirement, before any trailing
/// whitespace). Used by [`crate::FilterSpec::parse`] for `-l <selector> text`.
pub(crate) fn parse_at(src: &str, start: usize) -> Result<(LabelSelector, usize), FilterError> {
    let b = src.as_bytes();
    let mut reqs = Vec::new();
    let mut pos = start;
    loop {
        let (req, end) = parse_requirement(src, pos)?;
        reqs.push(req);
        let after = ws_end(b, end);
        if b.get(after) == Some(&b',') {
            pos = after + 1;
            continue;
        }
        if let Some(c) = src[end..].chars().next()
            && !c.is_whitespace()
        {
            return Err(err(
                end,
                format!("unexpected '{c}' after label requirement"),
            ));
        }
        return Ok((LabelSelector { reqs }, end));
    }
}

fn parse_requirement(src: &str, pos: usize) -> Result<(Requirement, usize), FilterError> {
    let b = src.as_bytes();
    let i = ws_end(b, pos);
    if b.get(i) == Some(&b'!') {
        let (key, end) = parse_key(src, i + 1)?;
        return Ok((Requirement::Exists { key, negate: true }, end));
    }
    let (key, after_key) = parse_key(src, i)?;
    let q = ws_end(b, after_key);
    let rest = &src[q..];

    let equals = |op_len: usize, negate: bool| -> Result<(Requirement, usize), FilterError> {
        let vstart = ws_end(b, q + op_len);
        let (value, end) = parse_value(src, vstart)?;
        Ok((
            Requirement::Equals {
                key: key.clone(),
                value,
                negate,
            },
            end,
        ))
    };

    if rest.starts_with("==") {
        equals(2, false)
    } else if rest.starts_with("!=") {
        equals(2, true)
    } else if rest.starts_with('=') {
        equals(1, false)
    } else if let Some(after) = keyword(src, q, "notin") {
        let (values, end) = parse_set(src, after)?;
        Ok((
            Requirement::In {
                key,
                values,
                negate: true,
            },
            end,
        ))
    } else if let Some(after) = keyword(src, q, "in") {
        let (values, end) = parse_set(src, after)?;
        Ok((
            Requirement::In {
                key,
                values,
                negate: false,
            },
            end,
        ))
    } else {
        Ok((Requirement::Exists { key, negate: false }, after_key))
    }
}

/// Parse `"(" value ("," value)* ")"` starting at `pos` (the text after `in`).
fn parse_set(src: &str, pos: usize) -> Result<(Vec<String>, usize), FilterError> {
    let b = src.as_bytes();
    let mut p = ws_end(b, pos);
    if b.get(p) != Some(&b'(') {
        return Err(err(p, "expected '(' to start a set of values"));
    }
    p += 1;
    let mut values = Vec::new();
    loop {
        p = ws_end(b, p);
        let (value, end) = parse_value(src, p)?;
        if value.is_empty() {
            return Err(err(p, "expected a label value"));
        }
        values.push(value);
        p = ws_end(b, end);
        match b.get(p) {
            Some(b',') => p += 1,
            Some(b')') => return Ok((values, p + 1)),
            Some(&c) => {
                return Err(err(
                    p,
                    format!(
                        "expected ',' or ')' in set of values, found '{}'",
                        c as char
                    ),
                ));
            }
            None => return Err(err(p, "unterminated set of values, expected ')'")),
        }
    }
}

fn parse_key(src: &str, pos: usize) -> Result<(String, usize), FilterError> {
    let b = src.as_bytes();
    let end = token_end(b, pos, is_key_byte);
    if end == pos {
        return Err(err(pos, "expected a label key"));
    }
    let key = &src[pos..end];
    validate_key(key).map_err(|m| err(pos, m))?;
    Ok((key.to_owned(), end))
}

fn parse_value(src: &str, pos: usize) -> Result<(String, usize), FilterError> {
    let b = src.as_bytes();
    let end = token_end(b, pos, is_value_byte);
    let value = &src[pos..end];
    if !value.is_empty() && !valid_name_like(value, 63) {
        return Err(err(
            pos,
            format!(
                "invalid label value `{value}`: must be at most 63 characters, start and end with a letter or digit"
            ),
        ));
    }
    Ok((value.to_owned(), end))
}

/// Keys are `[prefix/]name`. The prefix is a DNS subdomain and the name is a
/// qualified name, as in the Kubernetes API.
fn validate_key(key: &str) -> Result<(), String> {
    if key.bytes().filter(|&c| c == b'/').count() > 1 {
        return Err(format!(
            "invalid label key `{key}`: at most one '/' is allowed"
        ));
    }
    let name = match key.split_once('/') {
        Some((prefix, name)) => {
            if !valid_prefix(prefix) {
                return Err(format!("invalid label key prefix `{prefix}`"));
            }
            name
        }
        None => key,
    };
    if valid_name_like(name, 63) {
        Ok(())
    } else {
        Err(format!(
            "invalid label key name `{name}`: must be 1-63 characters, start and end with a letter or digit, and contain only letters, digits, '-', '_' or '.'"
        ))
    }
}

fn valid_prefix(p: &str) -> bool {
    let b = p.as_bytes();
    !b.is_empty()
        && b.len() <= 253
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'.')
        && b[0] != b'-'
        && b[0] != b'.'
        && b[b.len() - 1] != b'-'
        && b[b.len() - 1] != b'.'
}

/// `[A-Za-z0-9]([-A-Za-z0-9_.]*[A-Za-z0-9])?`, at most `max` bytes.
fn valid_name_like(s: &str, max: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= max
        && b.iter().all(|&c| is_value_byte(c))
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
}

fn is_key_byte(c: u8) -> bool {
    is_value_byte(c) || c == b'/'
}

fn is_value_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || c == b'.'
}

/// Index of the first byte at or after `pos` that fails `ok`.
fn token_end(b: &[u8], pos: usize, ok: fn(u8) -> bool) -> usize {
    let mut i = pos;
    while i < b.len() && ok(b[i]) {
        i += 1;
    }
    i
}

/// Skip ASCII whitespace starting at `pos`.
pub(crate) fn ws_end(b: &[u8], pos: usize) -> usize {
    let mut i = pos;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// If `word` appears at `pos` as a whole word (followed by whitespace, `(` or
/// the end of input), return the offset just after it.
fn keyword(src: &str, pos: usize, word: &str) -> Option<usize> {
    let rest = src.get(pos..)?;
    let after = rest.strip_prefix(word)?;
    match after.as_bytes().first() {
        None => Some(pos + word.len()),
        Some(&c) if c.is_ascii_whitespace() || c == b'(' => Some(pos + word.len()),
        Some(_) => None,
    }
}

fn err(position: usize, message: impl Into<String>) -> FilterError {
    FilterError {
        position,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn sel(s: &str) -> LabelSelector {
        LabelSelector::parse(s).unwrap_or_else(|e| panic!("{s:?} should parse: {e}"))
    }

    #[test]
    fn selectors_match_labels_with_kubernetes_semantics() {
        let l = labels(&[
            ("app", "web"),
            ("tier", "fe"),
            ("empty", ""),
            ("app.kubernetes.io/name", "web"),
        ]);
        for (selector, expected) in [
            ("app=web", true),
            ("app==web", true),
            ("app=api", false),
            ("app!=api", true),
            ("app!=web", false),
            // An absent key satisfies `!=` and `notin`, but not `=` or `in`.
            ("zone!=eu", true),
            ("zone=eu", false),
            ("zone notin (eu)", true),
            ("zone in (eu)", false),
            ("empty=", true),
            ("empty=x", false),
            ("tier in (fe,be)", true),
            ("tier in (be,db)", false),
            ("tier notin (be,db)", true),
            ("tier notin (fe,be)", false),
            ("app", true),
            ("zone", false),
            ("!zone", true),
            ("!app", false),
            // Requirements are ANDed.
            ("app=web,tier=fe", true),
            ("app=web,tier=be", false),
            ("app,!zone,tier notin (be)", true),
            // Whitespace around operators.
            ("app = web", true),
            ("app != api", true),
            ("app  in  ( web , api )", true),
            ("app notin(api)", true),
            ("app.kubernetes.io/name=web", true),
            ("app.kubernetes.io/name", true),
        ] {
            assert_eq!(sel(selector).matches(&l), expected, "{selector:?}");
        }
    }

    #[test]
    fn canonical_display_round_trips() {
        for s in [
            "app=web",
            "app!=web",
            "tier in (fe,be)",
            "tier notin (fe)",
            "app",
            "!app",
            "app=web,tier notin (fe,be),!zone,env",
        ] {
            let parsed = sel(s);
            assert_eq!(parsed.to_string(), s, "canonical form of {s:?}");
            assert_eq!(sel(&parsed.to_string()), parsed);
        }
        // Spacing is normalised.
        assert_eq!(sel(" app  ==  web ").to_string(), "app=web");
    }

    #[test]
    fn errors_say_what_is_wrong_and_where() {
        let long_value = format!("app={}", "x".repeat(64));
        for (input, position, message) in [
            ("", 0, "expected a label key"),
            ("app=web,", 8, "expected a label key"),
            ("!", 1, "expected a label key"),
            ("tier in (fe,be", 14, "unterminated"),
            ("tier in fe", 8, "expected '('"),
            ("tier in (fe be)", 12, "found 'b'"),
            ("tier in (fe,)", 12, "expected a label value"),
            // Must not silently become `app=web` plus a text filter.
            ("app=web!x", 7, "unexpected '!'"),
            ("a=b=c", 3, "unexpected '='"),
            ("app=web nginx", 8, ""),
            ("-app=x", 0, "invalid label key"),
            ("app=-x", 4, "invalid label value"),
            ("a//b=c", 0, "at most one '/'"),
            (long_value.as_str(), 4, "invalid label value"),
        ] {
            let e = LabelSelector::parse(input).expect_err(input);
            assert_eq!(e.position, position, "{input:?}: {e}");
            assert!(e.message.contains(message), "{input:?}: {e}");
        }
        // `parse_at` stops where the selector does, leaving the text clause.
        let (s, end) = parse_at("app=web nginx", 0).expect("parses");
        assert_eq!((s.to_string().as_str(), end), ("app=web", 7));
    }
}
