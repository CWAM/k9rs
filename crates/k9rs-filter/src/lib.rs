//! Filter language for table views.
//!
//! Phase 0 contract: [`FilterSpec::compile`] turns the text typed after `/` into
//! a matcher over a row's text. Grammar (extended in Phase 1):
//!
//! * `foo`   – regex, smart-case (case-insensitive unless it contains an upper-case letter)
//! * `!foo`  – inverse match
//! * `~foo`  – fuzzy match (nucleo)
//!
//! Falls back to literal substring matching when the regex is invalid.

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher};
use regex::{Regex, RegexBuilder};

/// A compiled filter.
#[derive(Debug, Clone)]
pub struct FilterSpec {
    inverse: bool,
    kind: Kind,
}

#[derive(Debug, Clone)]
enum Kind {
    All,
    Regex(Regex),
    Fuzzy(String),
}

impl FilterSpec {
    /// Compile the filter text. Never fails: invalid regexes degrade to literals.
    pub fn compile(input: &str) -> Self {
        let (inverse, rest) = input
            .strip_prefix('!')
            .map_or((false, input), |r| (true, r));
        if rest.is_empty() {
            return Self {
                inverse: false,
                kind: Kind::All,
            };
        }
        if let Some(fz) = rest.strip_prefix('~') {
            return Self {
                inverse,
                kind: Kind::Fuzzy(fz.to_owned()),
            };
        }
        let smart_insensitive = !rest.chars().any(char::is_uppercase);
        let build = |pat: &str| {
            RegexBuilder::new(pat)
                .case_insensitive(smart_insensitive)
                .build()
        };
        let re = build(rest).or_else(|_| build(&regex::escape(rest)));
        // `escape`d patterns are always valid.
        let re = re.unwrap_or_else(|_| Regex::new("$^").expect("static regex"));
        Self {
            inverse,
            kind: Kind::Regex(re),
        }
    }

    /// Does `text` pass the filter?
    pub fn matches(&self, text: &str) -> bool {
        let hit = match &self.kind {
            Kind::All => return true,
            Kind::Regex(re) => re.is_match(text),
            Kind::Fuzzy(p) => {
                let mut matcher = Matcher::new(Config::DEFAULT);
                let pat = Pattern::new(
                    p,
                    CaseMatching::Smart,
                    Normalization::Smart,
                    AtomKind::Fuzzy,
                );
                !pat.match_list([text], &mut matcher).is_empty()
            }
        };
        hit != self.inverse
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_case() {
        assert!(FilterSpec::compile("nginx").matches("NGINX-1"));
        assert!(!FilterSpec::compile("NGINX").matches("nginx-1"));
    }

    #[test]
    fn inverse_and_empty() {
        assert!(FilterSpec::compile("").matches("anything"));
        assert!(!FilterSpec::compile("!kube").matches("kube-system"));
        assert!(FilterSpec::compile("!kube").matches("default"));
    }

    #[test]
    fn invalid_regex_is_literal() {
        assert!(FilterSpec::compile("a(b").matches("xa(by"));
    }

    #[test]
    fn fuzzy() {
        assert!(FilterSpec::compile("~ngx").matches("nginx-deployment"));
        assert!(!FilterSpec::compile("~zzz").matches("nginx"));
    }
}
