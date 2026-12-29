//! Filter language for table views: the single owner of "does this row match
//! what the user typed after `/`".
//!
//! # Grammar
//!
//! ```text
//! filter := [ "-l" WS selector ] [ text ]
//! text   := [ "!" ] ( "-f" WS fuzzy | "~" fuzzy | regex )
//! ```
//!
//! * `foo`: regex with **smart case** (case-insensitive unless the pattern
//!   contains an uppercase literal, as in ripgrep). A pattern that is not a
//!   valid regex is matched as a literal substring instead of being rejected.
//! * `!foo`: inverse. The row passes when the text clause does **not** match.
//! * `-f foo` or `~foo`: fuzzy, using nucleo. Words are separate atoms, so
//!   `-f ngx dep` needs both. Rows are ranked by score.
//! * `-l app=web,tier in (fe,be)`: a Kubernetes label selector, see [`LabelSelector`].
//! * `-l app=web nginx`: a selector and a text clause together. The selector ends
//!   at the first whitespace that does not continue it, so text follows it.
//!
//! * `app=web` (no whitespace, no `-l`): treated as a label selector when the
//!   whole input parses as one with a value comparison (`=`, `==`, `!=`), like
//!   k9s's `IsLabelSelector`. `-lapp=web` works too. A bare word (`nginx`) stays a regex.
//!
//! `-l` and `-f` must be followed by whitespace, so `-foo` is still a regex.
//! Only a leading `-l` is recognised. Text such as `nginx -l x` is a regex.
//!
//! # Use
//!
//! Compile once per keystroke, then match many rows:
//!
//! ```
//! use std::collections::BTreeMap;
//! use k9rs_filter::FilterSpec;
//!
//! let spec = FilterSpec::compile("-l app=web nginx");
//! let labels = BTreeMap::from([("app".to_owned(), "web".to_owned())]);
//! let hit = spec.matches_row("nginx-7d9f", &labels).expect("matches");
//! assert_eq!(hit.ranges, vec![0..5]);
//! ```

mod json;
mod label;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use regex::{Regex, RegexBuilder};

pub use json::{equality_selector, labels_of, selector_string};
pub use label::LabelSelector;

/// A compiled filter.
///
/// Compile with [`FilterSpec::compile`] (infallible) or [`FilterSpec::parse`]
/// (reports label-selector errors). Matching never allocates for a boolean
/// [`matches`](FilterSpec::matches) check.
#[derive(Debug, Clone)]
pub struct FilterSpec {
    source: String,
    labels: Option<LabelSelector>,
    inverse: bool,
    text: Text,
}

/// The text clause of a filter.
#[derive(Debug, Clone)]
enum Text {
    /// No text clause: matches every row.
    All,
    /// Regex with smart case, or a literal fallback.
    Regex(Regex),
    /// Fuzzy pattern, compiled once. `Arc` keeps [`FilterSpec`] `Clone`.
    Fuzzy(Arc<Pattern>),
    /// The filter is invalid (a bad `-l` clause in [`FilterSpec::compile`]). Matches nothing.
    Never,
}

/// The result of a successful row match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Match {
    /// Ranking score. Higher is better. Scores are comparable only within one filter.
    /// Fuzzy filters use nucleo's score. Regex filters use the total number of
    /// matched bytes. Label-only and inverse filters use `0`.
    pub score: u32,
    /// Byte ranges in the row text to highlight, sorted and non-overlapping.
    /// Empty for label-only and inverse filters.
    pub ranges: Vec<Range<usize>>,
}

/// An error in the filter text, such as a malformed `-l` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError {
    /// Byte offset into the input where the problem was detected.
    pub position: usize,
    /// What went wrong, in plain words.
    pub message: String,
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at byte {})", self.message, self.position)
    }
}

impl std::error::Error for FilterError {}

impl FilterSpec {
    /// Parse the text typed after `/`, reporting errors in `-l` selectors.
    ///
    /// # Errors
    ///
    /// Returns a [`FilterError`] with the byte offset of the problem when the
    /// `-l` selector is malformed. Regex and fuzzy text never fail to parse.
    pub fn parse(input: &str) -> Result<Self, FilterError> {
        let b = input.as_bytes();
        let (labels, text_src) =
            if input.starts_with("-l") && b.get(2).is_none_or(u8::is_ascii_whitespace) {
                let start = label::ws_end(b, 2);
                if start == b.len() {
                    return Err(FilterError {
                        position: start,
                        message: "expected a label selector after -l".to_owned(),
                    });
                }
                let (sel, end) = label::parse_at(input, start)?;
                (Some(sel), &input[label::ws_end(b, end)..])
            } else if let Some(sel) = implicit_selector(input) {
                // k9s `IsLabelSelector`: `app=web` and `-lapp=web` need no `-l `.
                (Some(sel), "")
            } else {
                (None, input)
            };
        let (inverse, text) = parse_text(text_src);
        let inverse = inverse && !matches!(text, Text::All);
        Ok(Self {
            source: input.to_owned(),
            labels,
            inverse,
            text,
        })
    }

    /// Compile the filter text. Never fails.
    ///
    /// An invalid `-l` clause makes the filter match nothing. Call
    /// [`FilterSpec::parse`] to get the error for display.
    pub fn compile(input: &str) -> Self {
        Self::parse(input).unwrap_or_else(|_| Self {
            source: input.to_owned(),
            labels: None,
            inverse: false,
            text: Text::Never,
        })
    }

    /// `true` if the filter accepts every row (nothing typed, or only `!`).
    pub fn is_empty(&self) -> bool {
        self.labels.is_none() && !self.inverse && matches!(self.text, Text::All)
    }

    /// `true` for a non-inverse fuzzy filter (`-f` / `~`): rows carry meaningful
    /// [`Match::score`]s and callers should rank by them.
    pub fn ranks_by_score(&self) -> bool {
        !self.inverse && matches!(self.text, Text::Fuzzy(_))
    }

    /// The label selector, if the filter has a `-l` clause. Use it to push the
    /// selector to the API server with [`Display`](fmt::Display) on [`LabelSelector`].
    pub fn label_selector(&self) -> Option<&LabelSelector> {
        self.labels.as_ref()
    }

    /// If every row this filter accepts is also accepted by `previous`, and
    /// that can be told from the two alone, the literal this filter looks for.
    /// A table can then filter the rows `previous` left instead of all rows, as
    /// when a letter is typed after a word.
    ///
    /// `None` whenever in doubt: only two plain words (no regex syntax, not
    /// inverted, not fuzzy) under the same label selector qualify, where the
    /// new one contains the old one.
    pub fn narrows(&self, previous: &Self) -> Option<&str> {
        let new = self.literal()?;
        // With smart case a new capital only makes the match stricter.
        (self.labels == previous.labels && new.contains(previous.literal()?)).then_some(new)
    }

    /// The text clause of a non-inverse regex without any regex syntax.
    fn literal(&self) -> Option<&str> {
        let Text::Regex(re) = &self.text else {
            return None;
        };
        let meta = |c| r"\.+*?()|[]{}^$".contains(c);
        (!self.inverse && !re.as_str().contains(meta)).then(|| re.as_str())
    }

    /// Does `text` pass the **text clause**? Labels are ignored, so this is
    /// useful only for filters without `-l`. Use [`matches_row`](Self::matches_row)
    /// otherwise.
    pub fn matches(&self, text: &str) -> bool {
        let hit = match &self.text {
            Text::All => true,
            Text::Never => false,
            Text::Regex(re) => re.is_match(text),
            Text::Fuzzy(p) => fuzzy_score(p, text).is_some(),
        };
        hit != self.inverse
    }

    /// [`matches_row`](Self::matches_row) without the highlight ranges, which
    /// cost an allocation per row: whether the row passes, and for a fuzzy
    /// filter ([`ranks_by_score`](Self::ranks_by_score)) its score. The score
    /// of other filters is 0.
    pub fn rank_row(&self, text: &str, labels: &BTreeMap<String, String>) -> Option<u32> {
        if self.labels.as_ref().is_some_and(|sel| !sel.matches(labels)) {
            return None;
        }
        match &self.text {
            Text::Never => None,
            Text::Fuzzy(p) if !self.inverse => fuzzy_score(p, text),
            _ => self.matches(text).then_some(0),
        }
    }

    /// Match a row: its display text and its labels. Returns `None` when the
    /// row is filtered out, or `Some` with a score and highlight ranges.
    ///
    /// `labels` may be empty for rows without labels. Lookups do not allocate.
    pub fn matches_row(&self, text: &str, labels: &BTreeMap<String, String>) -> Option<Match> {
        if self.labels.as_ref().is_some_and(|sel| !sel.matches(labels)) {
            return None;
        }
        match &self.text {
            Text::Never => None,
            Text::All => Some(Match::default()),
            _ if self.inverse => self.matches(text).then(Match::default),
            Text::Regex(re) => regex_match(re, text),
            Text::Fuzzy(p) => fuzzy_match(p, text),
        }
    }
}

impl Default for FilterSpec {
    fn default() -> Self {
        Self::compile("")
    }
}

impl fmt::Display for FilterSpec {
    /// Echoes the filter as typed, for example in the prompt or title bar.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

/// k9s parity (`IsLabelSelector`): an input without whitespace that parses as a
/// whole label selector with a value comparison is a selector, so `app=web`
/// works without `-l`. `-lapp=web` (no space) is accepted too. A bare word such
/// as `nginx` is a valid selector (key exists) but stays a regex.
fn implicit_selector(input: &str) -> Option<LabelSelector> {
    let body = input.strip_prefix("-l").unwrap_or(input);
    if body.is_empty() || body.contains(char::is_whitespace) {
        return None;
    }
    LabelSelector::parse(body)
        .ok()
        .filter(LabelSelector::has_value_requirement)
}

/// Parse the text clause: optional `!`, then `-f`, `~` or regex.
/// Returns `(inverse, text)`.
fn parse_text(s: &str) -> (bool, Text) {
    let (inverse, rest) = match s.strip_prefix('!') {
        Some(r) => (true, r),
        None => (false, s),
    };
    if rest.is_empty() {
        return (false, Text::All);
    }
    let fuzzy_arg = rest
        .strip_prefix("-f")
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
        .or_else(|| rest.strip_prefix('~'));
    if let Some(pat) = fuzzy_arg {
        let pat = pat.trim();
        if pat.is_empty() {
            return (false, Text::All);
        }
        let p = Pattern::new(
            pat,
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        return (inverse, Text::Fuzzy(Arc::new(p)));
    }
    (inverse, regex_text(rest))
}

/// Smart-case regex. If the pattern is not valid regex syntax, match it as a literal.
fn regex_text(pat: &str) -> Text {
    let insensitive = !has_uppercase_literal(pat);
    let build = |p: &str| RegexBuilder::new(p).case_insensitive(insensitive).build();
    match build(pat).or_else(|_| build(&regex::escape(pat))) {
        Ok(re) => Text::Regex(re),
        Err(_) => Text::Never,
    }
}

/// All non-overlapping byte ranges of the literal `needle` in `hay`, with smart
/// case: insensitive unless the needle has an upper-case letter. Case folding is
/// ASCII-only so byte offsets stay valid.
#[must_use]
pub fn find_literal(hay: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let ranges = |h: &str, n: &str| h.match_indices(n).map(|(i, m)| i..i + m.len()).collect();
    if needle.chars().any(char::is_uppercase) {
        ranges(hay, needle)
    } else {
        ranges(&hay.to_ascii_lowercase(), &needle.to_ascii_lowercase())
    }
}

/// Does the pattern contain an uppercase letter outside an escape? Mirrors
/// ripgrep's smart case, which ignores `\D`, `\W` and `\S` and the `{Lu}` in `\p{Lu}`.
fn has_uppercase_literal(pat: &str) -> bool {
    let mut chars = pat.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let escape = chars.next();
            if matches!(escape, Some('p' | 'P')) && chars.peek() == Some(&'{') {
                for skipped in chars.by_ref() {
                    if skipped == '}' {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_uppercase() {
            return true;
        }
    }
    false
}

fn regex_match(re: &Regex, text: &str) -> Option<Match> {
    let all: Vec<Range<usize>> = re.find_iter(text).map(|m| m.range()).collect();
    if all.is_empty() {
        return None;
    }
    let mut score: u32 = 0;
    let mut ranges = all;
    ranges.retain(|r| !r.is_empty());
    for r in &ranges {
        score = score.saturating_add(u32::try_from(r.len()).unwrap_or(u32::MAX));
    }
    Some(Match { score, ranges })
}

/// Per-thread scratch for nucleo: the matcher's buffers, a reusable char buffer
/// for non-ASCII haystacks, and the index buffer. Matching allocates nothing in
/// the steady state.
struct Scratch {
    matcher: Matcher,
    chars: Vec<char>,
    indices: Vec<u32>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch {
        matcher: Matcher::new(Config::DEFAULT),
        chars: Vec::new(),
        indices: Vec::new(),
    });
}

/// Haystack as nucleo sees it. nucleo's own `Utf32Str::new` collapses graphemes,
/// which would break char-to-byte mapping for highlights, so build one `char`
/// per Unicode scalar value here.
fn haystack<'a>(text: &'a str, chars: &'a mut Vec<char>) -> Utf32Str<'a> {
    if text.is_ascii() {
        Utf32Str::Ascii(text.as_bytes())
    } else {
        chars.clear();
        chars.extend(text.chars());
        Utf32Str::Unicode(chars)
    }
}

fn fuzzy_score(p: &Pattern, text: &str) -> Option<u32> {
    SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        let Scratch { matcher, chars, .. } = &mut *s;
        p.score(haystack(text, chars), matcher)
    })
}

fn fuzzy_match(p: &Pattern, text: &str) -> Option<Match> {
    SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        let Scratch {
            matcher,
            chars,
            indices,
        } = &mut *s;
        indices.clear();
        let score = p.indices(haystack(text, chars), matcher, indices)?;
        indices.sort_unstable();
        indices.dedup();
        Some(Match {
            score,
            ranges: char_ranges(text, indices),
        })
    })
}

/// Convert sorted, unique char indices into merged byte ranges.
fn char_ranges(text: &str, indices: &[u32]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut want = indices.iter().map(|&i| i as usize).peekable();
    for (ci, (bi, ch)) in text.char_indices().enumerate() {
        let Some(&next) = want.peek() else { break };
        if next == ci {
            want.next();
            let end = bi + ch.len_utf8();
            match ranges.last_mut() {
                Some(r) if r.end == bi => r.end = end,
                _ => ranges.push(bi..end),
            }
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lbl(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn spec(s: &str) -> FilterSpec {
        FilterSpec::compile(s)
    }

    #[test]
    fn literal_search_uses_smart_case() {
        assert_eq!(find_literal("Nginx nginx", "nginx"), vec![0..5, 6..11]);
        assert_eq!(find_literal("Nginx nginx", "Nginx"), vec![0..5]);
        let found = find_literal("abc", "");
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn text_clause_matches_as_typed() {
        for (filter, text, expected) in [
            // Smart case.
            ("nginx", "NGINX-1", true),
            ("NGINX", "nginx-1", false),
            // \D is a class, not a literal capital.
            (r"\Dfoo", "XFOO", true),
            // Regex.
            (r"^kube-.*$", "kube-system", true),
            ("web|api", "API-gw", true),
            ("web|api", "db", false),
            ("nginx -l x", "nginx", false),
            ("-foo", "x-foo", true),
            ("-foo", "foo", false),
            ("-lfoo", "x-lfoo", true),
            // An invalid regex is a literal, still with smart case.
            ("a(b", "xa(by", true),
            ("(Q", "x(Qy", true),
            ("(Q", "x(qy", false),
            ("(q", "x(QY", true),
            ("a\\", "xa\\y", true),
            // Inverse.
            ("!kube", "kube-system", false),
            ("!kube", "default", true),
            ("!~zzz", "nginx", true),
            ("!~ngx", "nginx", false),
            ("!-f zzz", "nginx", true),
            // A filter with no pattern accepts everything.
            ("", "anything", true),
            ("!", "anything", true),
            ("!-f", "x", true),
            ("!~", "x", true),
            // Fuzzy: `-f` and `~`, all words required, smart case.
            ("~ngx", "nginx-deployment", true),
            ("-f ngx", "nginx-deployment", true),
            ("~zzz", "nginx", false),
            ("-f zzz", "nginx", false),
            ("-f ngx dep", "nginx-deployment", true),
            ("-f ngx zzz", "nginx-deployment", false),
            ("-f ngx", "NGINX", true),
            ("-f NGX", "nginx", false),
            ("-f NGX", "NGINX", true),
            // Unicode.
            ("é", "café", true),
            ("-f cfé", "café", true),
            ("日本", "日本語", true),
        ] {
            assert_eq!(spec(filter).matches(text), expected, "{filter:?} {text:?}");
        }
    }

    #[test]
    fn smart_case_ignores_escapes() {
        for (pattern, expected) in [
            ("Foo", true),
            (r"\Wfoo", false),
            (r"\p{Lu}x", false),
            (r"\S+", false),
            // An escaped backslash is a literal, and the A after it is a real capital.
            (r"\\A", true),
        ] {
            assert_eq!(has_uppercase_literal(pattern), expected, "{pattern}");
        }
    }

    #[test]
    fn matches_report_what_to_highlight() {
        for (filter, text, expected) in [
            ("nginx", "nginx-web-nginx", vec!["nginx", "nginx"]),
            ("a(b", "xa(by", vec!["a(b"]),
            ("x*", "abc", vec![]),
            ("-f nginx", "nginx-deployment", vec!["nginx"]),
            ("-f ngx", "nginx-deployment", vec!["ng", "x"]),
            // Byte offsets, not char offsets.
            ("-f ngx", "café-ngx", vec!["ngx"]),
            ("!kube", "default", vec![]),
            ("", "x", vec![]),
        ] {
            let m = spec(filter)
                .matches_row(text, &BTreeMap::new())
                .expect(filter);
            let picked: Vec<&str> = m.ranges.iter().map(|r| &text[r.clone()]).collect();
            assert_eq!(picked, expected, "{filter:?} {text:?}");
        }
        for (filter, text) in [("zzz", "abc"), ("!kube", "kube-dns")] {
            let m = spec(filter).matches_row(text, &BTreeMap::new());
            assert_eq!(m, None, "{filter:?} {text:?}");
        }
    }

    #[test]
    fn fuzzy_ranks_tighter_matches_higher() {
        let s = spec("-f api");
        let score = |text| s.matches_row(text, &BTreeMap::new()).expect(text).score;
        assert!(score("api-server") > score("a-pod-with-i-and-p"));
    }

    #[test]
    fn selectors_and_text_must_both_hold() {
        for (filter, text, labels, expected) in [
            ("-l app=web", "anything", &[("app", "web")][..], true),
            ("-l app=web", "anything", &[("app", "api")], false),
            ("-l app=web", "anything", &[], false),
            ("-l app=web nginx", "nginx-7d9f", &[("app", "web")], true),
            ("-l app=web    nginx", "nginx", &[("app", "web")], true),
            ("-l app=web nginx", "redis", &[("app", "web")], false),
            ("-l app=web nginx", "nginx", &[("app", "api")], false),
            (
                "-l tier in (fe,be) !kube",
                "default",
                &[("tier", "fe")],
                true,
            ),
            (
                "-l tier in (fe,be) !kube",
                "kube-system",
                &[("tier", "fe")],
                false,
            ),
            ("-l app=web -f ngx", "nginx", &[("app", "web")], true),
            // k9s: a bare `key=value` needs no `-l`.
            ("app=web,env!=dev", "x", &[("app", "web")], true),
            (
                "app=web,env!=dev",
                "x",
                &[("app", "web"), ("env", "dev")],
                false,
            ),
            // A bad selector matches nothing.
            ("-l =web", "x", &[("app", "web")], false),
        ] {
            let got = spec(filter).matches_row(text, &lbl(labels)).is_some();
            assert_eq!(got, expected, "{filter:?} {text:?} {labels:?}");
        }
    }

    #[test]
    fn only_selector_shaped_input_becomes_a_label_selector() {
        for (filter, selector) in [
            (
                "-l app=web,tier notin (be) nginx",
                "app=web,tier notin (be)",
            ),
            ("-l app=", "app="),
            ("-lapp=web", "app=web"),
            ("app=web,env!=dev", "app=web,env!=dev"),
        ] {
            let got = spec(filter).label_selector().map(ToString::to_string);
            assert_eq!(got.as_deref(), Some(selector), "{filter:?}");
        }
        for filter in [
            "nginx",
            "!nginx",
            "=fred",
            "fred=",
            "a=b c",
            "web|api",
            "-foo",
            "-lfoo",
            "nginx -l x",
            "-f nginx",
        ] {
            assert!(spec(filter).label_selector().is_none(), "{filter:?}");
        }
    }

    #[test]
    fn parse_reports_selector_errors_with_the_position_in_the_whole_input() {
        for (input, position, message) in [
            ("-l app=web,", 11, "expected a label key"),
            ("-l   ", 5, "expected a label selector"),
            ("-l tier in (fe be)", 15, "found 'b'"),
        ] {
            let e = FilterSpec::parse(input).expect_err(input);
            assert_eq!(e.position, position, "{input:?}: {e}");
            assert!(e.message.contains(message), "{input:?}: {e}");
        }
        assert!(FilterSpec::parse("(unbalanced").is_ok(), "text never fails");
    }

    #[test]
    fn empty_display_and_ranking_flags() {
        for (filter, empty, ranks) in [
            ("", true, false),
            ("!", true, false),
            ("!-f", true, false),
            ("nginx", false, false),
            ("!nginx", false, false),
            ("~ngx", false, true),
            ("-l a=b ~ngx", false, true),
            ("!~ngx", false, false),
            ("-l =web", false, false),
        ] {
            let s = spec(filter);
            assert_eq!(s.is_empty(), empty, "{filter:?}");
            assert_eq!(s.ranks_by_score(), ranks, "{filter:?}");
            assert_eq!(s.to_string(), filter, "echoed as typed");
        }
        assert!(FilterSpec::default().is_empty());
    }
}

#[cfg(test)]
mod narrow_tests {
    use super::*;

    #[test]
    fn only_a_longer_plain_word_narrows() {
        for (previous, next, narrows) in [
            ("web", "webs", true),
            ("web", "a-web", true),
            ("web", "web", true),
            ("web", "Web-1", false),
            ("web", "webS", true),
            ("Web", "Webs", true),
            ("webs", "web", false),
            ("web", "wes", false),
            ("é", "né", true),
            ("-l a=b web", "-l a=b webs", true),
            ("web", "-l a=b webs", false),
            ("-l a=b web", "webs", false),
            ("web", "web|db", false),
            ("web|db", "web|dbx", false),
            ("web", "web?", false),
            ("web", "web.", false),
            ("we(", "we(b", false),
            ("!web", "!webs", false),
            ("~web", "~webs", false),
            ("", "web", false),
            ("app", "app=web", false),
        ] {
            let (p, n) = (FilterSpec::compile(previous), FilterSpec::compile(next));
            assert_eq!(n.narrows(&p).is_some(), narrows, "{previous:?} → {next:?}");
        }
    }

    /// Whatever is said to narrow must not let in a row the previous filter
    /// kept out.
    #[test]
    fn a_narrower_filter_accepts_a_subset() {
        let words = [
            "", "a", "A", "ab", "aB", "b a", "-a", "a-", "s", "ſ", "k", "é", "É", "a.", "!a",
        ];
        let texts = [
            "a", "A", "ab", "AB", "aB", "xb a-", "-a", "ſ", "S", "\u{212a}", "é É",
        ];
        for p in words {
            for n in words {
                let (p_spec, n_spec) = (FilterSpec::compile(p), FilterSpec::compile(n));
                if n_spec.narrows(&p_spec).is_some() {
                    for t in texts {
                        assert!(!n_spec.matches(t) || p_spec.matches(t), "{p:?} {n:?} {t:?}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod rank_tests {
    use super::*;

    #[test]
    fn rank_row_agrees_with_matches_row() {
        let labels = BTreeMap::from([("app".to_owned(), "web".to_owned())]);
        for filter in [
            "",
            "web",
            "WEB",
            "!web",
            "^we",
            "x*",
            "-f wb",
            "~wb",
            "!-f wb",
            "-l app=web",
            "-l app=db",
            "(",
            "-f zz",
        ] {
            let spec = FilterSpec::compile(filter);
            for text in ["web 1/1 Running", "db 0/1", ""] {
                let full = spec.matches_row(text, &labels);
                let rank = spec.rank_row(text, &labels);
                assert_eq!(rank.is_some(), full.is_some(), "{filter:?} {text:?}");
                if spec.ranks_by_score() {
                    assert_eq!(rank, full.map(|m| m.score), "{filter:?} {text:?}");
                }
            }
        }
    }
}
