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

    fn none() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn lbl(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn spec(s: &str) -> FilterSpec {
        FilterSpec::compile(s)
    }

    fn ranges_text<'a>(text: &'a str, m: &Match) -> Vec<&'a str> {
        m.ranges.iter().map(|r| &text[r.clone()]).collect()
    }

    // ---- original Phase 0 behaviour ----

    #[test]
    fn literal_search_uses_smart_case() {
        assert_eq!(find_literal("Nginx nginx", "nginx"), vec![0..5, 6..11]);
        assert_eq!(find_literal("Nginx nginx", "Nginx"), vec![0..5]);
        assert!(find_literal("abc", "").is_empty());
    }

    #[test]
    fn smart_case() {
        assert!(spec("nginx").matches("NGINX-1"));
        assert!(!spec("NGINX").matches("nginx-1"));
    }

    #[test]
    fn inverse_and_empty() {
        assert!(spec("").matches("anything"));
        assert!(!spec("!kube").matches("kube-system"));
        assert!(spec("!kube").matches("default"));
    }

    #[test]
    fn invalid_regex_is_literal() {
        assert!(spec("a(b").matches("xa(by"));
    }

    #[test]
    fn fuzzy() {
        assert!(spec("~ngx").matches("nginx-deployment"));
        assert!(!spec("~zzz").matches("nginx"));
    }

    // ---- smart case ----

    #[test]
    fn smart_case_ignores_escaped_uppercase() {
        // \D is a class, not a literal capital, so the pattern stays insensitive.
        assert!(spec(r"\Dfoo").matches("xfoo"));
        assert!(has_uppercase_literal("Foo"));
        assert!(!has_uppercase_literal(r"\Wfoo"));
        assert!(!has_uppercase_literal(r"\p{Lu}x"));
        assert!(!has_uppercase_literal(r"\S+"));
        // An escaped backslash is a literal, and the A after it is a real capital.
        assert!(has_uppercase_literal(r"\\A"));
    }

    #[test]
    fn regex_metacharacters_work() {
        assert!(spec(r"^kube-.*$").matches("kube-system"));
        assert!(spec("web|api").matches("API-gw"));
        assert!(!spec("web|api").matches("db"));
    }

    // ---- regex fallback ----

    #[test]
    fn regex_fallback_is_case_smart_too() {
        // Invalid regex, so it becomes a literal. "Q" still makes it case-sensitive.
        assert!(spec("(Q").matches("x(Qy"));
        assert!(!spec("(Q").matches("x(qy"));
        assert!(spec("(q").matches("x(QY"));
    }

    #[test]
    fn regex_fallback_for_dangling_backslash() {
        assert!(spec("a\\").matches("xa\\y"));
    }

    #[test]
    fn regex_fallback_highlights_literal() {
        let m = spec("a(b").matches_row("xa(by", &none()).expect("hit");
        assert_eq!(ranges_text("xa(by", &m), vec!["a(b"]);
    }

    // ---- inverse ----

    #[test]
    fn inverse_row_match_has_no_ranges() {
        let m = spec("!kube")
            .matches_row("default", &none())
            .expect("passes");
        assert_eq!(m, Match::default());
        assert!(spec("!kube").matches_row("kube-dns", &none()).is_none());
    }

    #[test]
    fn inverse_fuzzy() {
        assert!(spec("!~zzz").matches("nginx"));
        assert!(!spec("!~ngx").matches("nginx"));
        assert!(spec("!-f zzz").matches("nginx"));
    }

    #[test]
    fn lone_bang_is_empty() {
        let s = spec("!");
        assert!(s.is_empty());
        assert!(s.matches("anything"));
        assert!(s.matches_row("anything", &none()).is_some());
    }

    #[test]
    fn inverse_empty_fuzzy_is_empty() {
        // `!-f` has no pattern, so it must not invert the empty filter into "nothing".
        assert!(spec("!-f").is_empty());
        assert!(spec("!~").is_empty());
        assert!(spec("!~").matches("x"));
    }

    // ---- fuzzy: -f and ~, ranking, highlights ----

    #[test]
    fn dash_f_and_tilde_are_equivalent() {
        for text in ["nginx-deployment", "redis"] {
            assert_eq!(
                spec("-f ngx").matches(text),
                spec("~ngx").matches(text),
                "text {text}"
            );
        }
        assert!(spec("-f ngx").matches("nginx-deployment"));
        assert!(!spec("-f zzz").matches("nginx"));
    }

    #[test]
    fn dash_f_requires_separator() {
        // `-foo` is a regex, not fuzzy "oo".
        assert!(spec("-foo").matches("x-foo"));
        assert!(!spec("-foo").matches("foo"));
    }

    #[test]
    fn fuzzy_ranks_tighter_match_higher() {
        let tight = spec("-f api")
            .matches_row("api-server", &none())
            .expect("hit");
        let loose = spec("-f api")
            .matches_row("a-pod-with-i-and-p", &none())
            .expect("hit");
        assert!(
            tight.score > loose.score,
            "tight={} loose={}",
            tight.score,
            loose.score
        );
    }

    #[test]
    fn fuzzy_ranking_orders_list() {
        let rows = ["zz-nginx-x", "nginx", "n-g-i-n-x", "other"];
        let s = spec("-f nginx");
        let mut hits: Vec<(&str, u32)> = rows
            .iter()
            .filter_map(|r| s.matches_row(r, &none()).map(|m| (*r, m.score)))
            .collect();
        hits.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        assert_eq!(hits.first().map(|h| h.0), Some("nginx"));
        assert!(hits.iter().all(|h| h.0 != "other"));
        assert_eq!(hits.len(), 3);
    }

    #[test]
    fn fuzzy_multiple_words_are_all_required() {
        assert!(spec("-f ngx dep").matches("nginx-deployment"));
        assert!(!spec("-f ngx zzz").matches("nginx-deployment"));
    }

    #[test]
    fn fuzzy_highlight_ranges_are_merged_and_valid() {
        let text = "nginx-deployment";
        let m = spec("-f nginx").matches_row(text, &none()).expect("hit");
        // "nginx" is contiguous, so it comes back as one range.
        assert_eq!(ranges_text(text, &m), vec!["nginx"]);
    }

    #[test]
    fn fuzzy_highlight_scattered_chars() {
        let text = "nginx-deployment";
        let m = spec("-f ngx").matches_row(text, &none()).expect("hit");
        let picked: String = ranges_text(text, &m).concat();
        assert_eq!(picked, "ngx");
        assert!(m.ranges.len() >= 2, "scattered match: {:?}", m.ranges);
    }

    #[test]
    fn fuzzy_highlight_unicode_uses_byte_offsets() {
        let text = "café-ngx";
        let m = spec("-f ngx").matches_row(text, &none()).expect("hit");
        let picked: String = ranges_text(text, &m).concat();
        assert_eq!(picked, "ngx");
        for r in &m.ranges {
            assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
        }
    }

    #[test]
    fn fuzzy_smart_case() {
        // Lowercase pattern: insensitive. Any uppercase in the pattern: sensitive.
        assert!(spec("-f ngx").matches("NGINX"));
        assert!(!spec("-f NGX").matches("nginx"));
        assert!(spec("-f NGX").matches("NGINX"));
    }

    // ---- regex highlight ranges and score ----

    #[test]
    fn regex_highlights_each_match() {
        let text = "nginx-web-nginx";
        let m = spec("nginx").matches_row(text, &none()).expect("hit");
        assert_eq!(m.ranges, vec![0..5, 10..15]);
        assert_eq!(m.score, 10);
    }

    #[test]
    fn regex_empty_matches_are_not_highlighted() {
        let m = spec("x*")
            .matches_row("abc", &none())
            .expect("matches empty");
        assert!(m.ranges.is_empty());
    }

    #[test]
    fn regex_no_match_is_none() {
        assert!(spec("zzz").matches_row("abc", &none()).is_none());
    }

    // ---- label selectors through the filter ----

    #[test]
    fn selector_only_matches_on_labels() {
        let s = spec("-l app=web");
        assert!(s.matches_row("anything", &lbl(&[("app", "web")])).is_some());
        assert!(s.matches_row("anything", &lbl(&[("app", "api")])).is_none());
        assert!(s.matches_row("anything", &none()).is_none());
        assert!(!s.is_empty());
    }

    #[test]
    fn selector_and_text_together() {
        let s = spec("-l app=web nginx");
        let labels = lbl(&[("app", "web")]);
        let m = s.matches_row("nginx-7d9f", &labels).expect("both hold");
        assert_eq!(m.ranges, vec![0..5]);
        assert!(s.matches_row("redis", &labels).is_none(), "text fails");
        assert!(
            s.matches_row("nginx", &lbl(&[("app", "api")])).is_none(),
            "labels fail"
        );
    }

    #[test]
    fn selector_with_set_and_inverse_text() {
        let s = spec("-l tier in (fe,be) !kube");
        let labels = lbl(&[("tier", "fe")]);
        assert!(s.matches_row("default", &labels).is_some());
        assert!(s.matches_row("kube-system", &labels).is_none());
    }

    #[test]
    fn selector_with_fuzzy_text() {
        let s = spec("-l app=web -f ngx");
        let m = s
            .matches_row("nginx", &lbl(&[("app", "web")]))
            .expect("hit");
        assert!(m.score > 0);
    }

    #[test]
    fn selector_followed_by_extra_spaces_text() {
        let s = spec("-l app=web    nginx");
        assert!(s.matches_row("nginx", &lbl(&[("app", "web")])).is_some());
    }

    #[test]
    fn selector_label_string_round_trips_for_api() {
        let s = FilterSpec::parse("-l app=web,tier notin (be) nginx").expect("parses");
        let sel = s.label_selector().expect("has selector");
        assert_eq!(sel.to_string(), "app=web,tier notin (be)");
    }

    #[test]
    fn selector_absent_when_not_given() {
        assert!(spec("nginx").label_selector().is_none());
        assert!(spec("-f nginx").label_selector().is_none());
    }

    #[test]
    fn leading_dash_l_needs_space() {
        // `-lfoo` is a regex, not a selector.
        assert!(spec("-lfoo").label_selector().is_none());
        assert!(spec("-lfoo").matches("x-lfoo"));
    }

    #[test]
    fn dash_l_only_recognised_at_start() {
        // `nginx -l x` is a regex; only a leading -l is a selector.
        let s = spec("nginx -l x");
        assert!(s.label_selector().is_none());
        assert!(!s.matches("nginx"));
    }

    // ---- parse errors ----

    #[test]
    fn parse_reports_selector_error_with_position() {
        let e = FilterSpec::parse("-l app=web,").expect_err("trailing comma");
        assert_eq!(e.position, 11);
        assert!(e.to_string().contains("expected a label key"), "{e}");
    }

    #[test]
    fn parse_dash_l_without_selector() {
        let e = FilterSpec::parse("-l   ").expect_err("empty");
        assert_eq!(e.position, 5);
        assert!(e.message.contains("expected a label selector"));
    }

    #[test]
    fn parse_error_position_counts_bytes_of_full_input() {
        // Position is relative to the whole input, not to the selector.
        let e = FilterSpec::parse("-l tier in (fe be)").expect_err("bad separator");
        assert_eq!(e.position, 15);
    }

    #[test]
    fn compile_with_bad_selector_matches_nothing_and_echoes_input() {
        let bad = spec("-l =web");
        assert!(!bad.is_empty());
        assert!(bad.label_selector().is_none());
        assert!(bad.matches_row("x", &lbl(&[("app", "web")])).is_none());
        assert!(!bad.matches("x"));
        assert_eq!(bad.to_string(), "-l =web");
        // Empty value is valid, so `app=` is a selector, not an error.
        assert!(spec("-l app=").label_selector().is_some());
    }

    #[test]
    fn parse_ok_for_plain_text_never_errors() {
        assert!(FilterSpec::parse("(unbalanced").is_ok());
        assert!(FilterSpec::parse("!~x").is_ok());
    }

    // ---- empty, display, default ----

    #[test]
    fn is_empty_and_display() {
        assert!(spec("").is_empty());
        assert!(FilterSpec::default().is_empty());
        assert!(!spec("nginx").is_empty());
        assert!(!spec("!nginx").is_empty());
        assert_eq!(spec("-l app=web nginx").to_string(), "-l app=web nginx");
        assert_eq!(spec("!~ngx").to_string(), "!~ngx");
        assert_eq!(spec("").to_string(), "");
    }

    #[test]
    fn matches_row_for_empty_filter_is_some_zero() {
        let m = spec("").matches_row("x", &none()).expect("passes");
        assert_eq!(m, Match::default());
    }

    // ---- performance (no timing assertions; see note) ----

    /// Filters 100k rows with each filter kind. Asserts only the match counts,
    /// because timing assertions are flaky on shared CI. Run with
    /// `cargo test -p k9rs-filter --release -- --nocapture bulk_filter_100k` to see the timings.
    #[test]
    fn bulk_filter_100k() {
        const N: usize = 100_000;
        let rows: Vec<String> = (0..N)
            .map(|i| format!("pod-{i:06}-{}", if i % 7 == 0 { "nginx" } else { "redis" }))
            .collect();
        let label_maps: Vec<BTreeMap<String, String>> = (0..N)
            .map(|i| {
                let tier = if i % 3 == 0 { "fe" } else { "be" };
                lbl(&[("app", "web"), ("tier", tier)])
            })
            .collect();

        let t = std::time::Instant::now();
        let regex = spec("nginx");
        let regex_hits = rows
            .iter()
            .filter(|r| regex.matches_row(r, &none()).is_some())
            .count();
        eprintln!("regex  100k: {:?}", t.elapsed());
        assert_eq!(regex_hits, N.div_ceil(7));
        // Uppercase in the pattern switches to case-sensitive, so nothing matches.
        assert_eq!(rows.iter().filter(|r| spec("NGINX").matches(r)).count(), 0);

        let t = std::time::Instant::now();
        let fuzzy = spec("-f nginx");
        let fuzzy_hits = rows.iter().filter(|r| fuzzy.matches(r)).count();
        eprintln!("fuzzy  100k: {:?}", t.elapsed());
        assert_eq!(fuzzy_hits, N.div_ceil(7));

        let t = std::time::Instant::now();
        let sel = spec("-l tier in (fe) redis");
        let sel_hits = rows
            .iter()
            .zip(&label_maps)
            .filter(|(r, l)| sel.matches_row(r, l).is_some())
            .count();
        eprintln!("label+text 100k: {:?}", t.elapsed());
        let expected = (0..N).filter(|i| i % 3 == 0 && i % 7 != 0).count();
        assert_eq!(sel_hits, expected);
    }

    // ---- unicode and robustness ----

    #[test]
    fn unicode_regex_and_fuzzy_do_not_panic() {
        assert!(spec("é").matches("café"));
        assert!(spec("-f cfé").matches("café"));
        assert!(spec("日本").matches_row("日本語", &none()).is_some());
    }

    // ---- k9s IsLabelSelector parity ----

    #[test]
    fn bare_selector_without_dash_l() {
        let s = spec("app=web,env!=dev");
        assert!(s.label_selector().is_some());
        assert!(s.matches_row("x", &lbl(&[("app", "web")])).is_some());
        assert!(
            s.matches_row("x", &lbl(&[("app", "web"), ("env", "dev")]))
                .is_none()
        );
        assert!(s.matches_row("x", &none()).is_none());
        // `-lapp=web` (no space) like k9s.
        assert!(spec("-lapp=web").label_selector().is_some());
    }

    #[test]
    fn bare_words_stay_regex() {
        for t in [
            "nginx", "!nginx", "=fred", "fred=", "a=b c", "web|api", "-foo",
        ] {
            assert!(spec(t).label_selector().is_none(), "{t}");
        }
        assert!(spec("nginx").matches("my-nginx"));
    }

    #[test]
    fn dash_l_still_works() {
        let s = spec("-l app=web nginx");
        assert!(s.label_selector().is_some());
        assert!(s.matches_row("nginx-1", &lbl(&[("app", "web")])).is_some());
    }

    #[test]
    fn ranks_by_score_only_for_plain_fuzzy() {
        assert!(spec("~ngx").ranks_by_score());
        assert!(spec("-l a=b ~ngx").ranks_by_score());
        assert!(!spec("!~ngx").ranks_by_score());
        assert!(!spec("ngx").ranks_by_score());
        assert!(!spec("").ranks_by_score());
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
