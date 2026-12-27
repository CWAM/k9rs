//! Syntax highlighting for YAML and JSON detail views, in the style of `bat`:
//! syntect's parser (pure-Rust `fancy-regex` engine) does the tokenising, and
//! scopes are mapped onto a [`Theme`]-derived palette.
//!
//! # Design
//!
//! * **Scopes, not syntect themes.** syntect's theme engine only produces RGB, so
//!   it could not follow a skin or be downsampled for 16-colour terminals. We take
//!   the scope stack of each token and classify it ([`TokenClass`]); each class has a
//!   ratatui [`Style`] in [`SyntaxTheme`], built from the [`Theme`] (dark/light base,
//!   overridden by the skin's `yaml` key/value/colon colours when present).
//! * **Lazy syntax set.** The [`SyntaxSet`] (syntect's bundled newlines pack) is
//!   loaded once in a [`OnceLock`] on first use, so startup pays nothing. The pack's
//!   contexts are deserialised lazily per syntax. Measured (the `load_cost` test,
//!   `--nocapture`): release build, `load_defaults_newlines()` ≈ 1 ms and the first
//!   YAML line (lazy context deserialisation) ≈ 6 ms; a debug build ≈ 30 ms + 48 ms.
//!   That is paid once, on the first detail view. A smaller custom dump was not
//!   worth the build-time machinery.
//! * **Incremental.** Only lines that are drawn get highlighted. Parse state is
//!   checkpointed every [`CHECKPOINT_EVERY`] lines, so jumping to line N parses at most
//!   that many lines before it, and rendered lines are cached until
//!   [`Highlighter::reset`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use syntect::parsing::{ParseState, Scope, ScopeStack, ScopeStackOp, SyntaxReference, SyntaxSet};

use crate::detail::Highlighter;
use crate::theme::{Theme, Variant};

/// Lines between parse-state checkpoints.
pub const CHECKPOINT_EVERY: usize = 32;
/// Rendered lines kept before the cache is dropped.
const MAX_CACHED_LINES: usize = 4096;

/// Languages the highlighter knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    /// YAML (also used for describe-ish `key: value` text).
    Yaml,
    /// JSON.
    Json,
}

impl Language {
    /// Guess from the first non-blank line: `{` or `[` means JSON, else YAML.
    pub fn detect(text: &str) -> Self {
        match text.trim_start().chars().next() {
            Some('{' | '[') => Self::Json,
            _ => Self::Yaml,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Yaml => "yaml",
            Self::Json => "json",
        }
    }
}

fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// What a token is, for styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenClass {
    /// Mapping keys.
    Key,
    /// The `:` between key and value.
    Colon,
    /// Other punctuation: `-`, brackets, commas, quotes.
    Punct,
    /// Strings and plain scalars.
    String,
    /// Numbers.
    Number,
    /// `true`, `false`, `null`.
    Constant,
    /// Comments.
    Comment,
    /// Anchors, aliases and tags.
    Anchor,
    /// Anything else.
    Text,
}

/// A [`Style`] per [`TokenClass`].
#[derive(Debug, Clone)]
pub struct SyntaxTheme {
    key: Style,
    colon: Style,
    punct: Style,
    string: Style,
    number: Style,
    constant: Style,
    comment: Style,
    anchor: Style,
    text: Style,
}

impl SyntaxTheme {
    /// Derive from a [`Theme`]: dark or light palette, with the skin's yaml
    /// key/value/colon colours taking over when the theme has them.
    pub fn from_theme(theme: &Theme) -> Self {
        let fg = |c: Color| Style::new().fg(c);
        let mut s = match theme.variant {
            Variant::Dark => Self {
                key: fg(Color::Cyan),
                colon: fg(Color::DarkGray),
                punct: fg(Color::DarkGray),
                string: fg(Color::Green),
                number: fg(Color::Yellow),
                constant: fg(Color::Magenta),
                comment: fg(Color::DarkGray).add_modifier(Modifier::ITALIC),
                anchor: fg(Color::LightRed),
                text: Style::new(),
            },
            Variant::Light => Self {
                key: fg(Color::Blue),
                colon: fg(Color::Gray),
                punct: fg(Color::Gray),
                string: fg(Color::Green),
                number: fg(Color::Red),
                constant: fg(Color::Magenta),
                comment: fg(Color::Gray).add_modifier(Modifier::ITALIC),
                anchor: fg(Color::Red),
                text: Style::new(),
            },
        };
        if let Some(k) = theme.yaml_key {
            s.key = k;
        }
        if let Some(c) = theme.yaml_colon {
            s.colon = c;
            s.punct = c;
        }
        if let Some(v) = theme.yaml_value {
            s.string = v;
            s.number = v;
            s.constant = v;
            s.text = v;
        }
        s
    }

    /// The style for a class.
    pub fn style(&self, class: TokenClass) -> Style {
        match class {
            TokenClass::Key => self.key,
            TokenClass::Colon => self.colon,
            TokenClass::Punct => self.punct,
            TokenClass::String => self.string,
            TokenClass::Number => self.number,
            TokenClass::Constant => self.constant,
            TokenClass::Comment => self.comment,
            TokenClass::Anchor => self.anchor,
            TokenClass::Text => self.text,
        }
    }
}

/// Scope prefixes used by [`classify`], parsed once.
struct Scopes {
    colon: [Scope; 3],
    punct: Scope,
    key: [Scope; 3],
    comment: Scope,
    number: Scope,
    constant: Scope,
    string: Scope,
    anchor: [Scope; 4],
}

fn scopes() -> &'static Scopes {
    static S: OnceLock<Scopes> = OnceLock::new();
    S.get_or_init(|| {
        let sc = |s: &str| Scope::new(s).unwrap_or_else(|_| Scope::new("source").expect("scope"));
        Scopes {
            colon: [
                sc("punctuation.separator.key-value"),
                sc("punctuation.separator.mapping"),
                sc("punctuation.separator.dictionary.key-value"),
            ],
            punct: sc("punctuation"),
            key: [
                sc("entity.name.tag"),
                sc("meta.mapping.key"),
                sc("meta.structure.dictionary.key"),
            ],
            comment: sc("comment"),
            number: sc("constant.numeric"),
            constant: sc("constant.language"),
            string: sc("string"),
            anchor: [
                sc("variable.other.alias"),
                sc("entity.name.type.anchor"),
                sc("storage.type.tag"),
                sc("entity.name.other.anchor"),
            ],
        }
    })
}

/// Classify a token by its scope stack (outermost first).
pub fn classify(stack: &[Scope]) -> TokenClass {
    let sc = scopes();
    let Some(inner) = stack.last() else {
        return TokenClass::Text;
    };
    if sc.colon.iter().any(|p| p.is_prefix_of(*inner)) {
        return TokenClass::Colon;
    }
    if sc.comment.is_prefix_of(*inner) || stack.iter().any(|s| sc.comment.is_prefix_of(*s)) {
        return TokenClass::Comment;
    }
    let any = |p: &Scope| stack.iter().any(|s| p.is_prefix_of(*s));
    // Keys include their quotes (JSON), so test this before generic punctuation.
    if sc.key.iter().any(any) {
        return TokenClass::Key;
    }
    if sc.punct.is_prefix_of(*inner) {
        return TokenClass::Punct;
    }
    if sc.anchor.iter().any(any) {
        return TokenClass::Anchor;
    }
    if any(&sc.number) {
        TokenClass::Number
    } else if any(&sc.constant) {
        TokenClass::Constant
    } else if any(&sc.string) {
        TokenClass::String
    } else {
        TokenClass::Text
    }
}

#[derive(Clone)]
struct Checkpoint {
    parse: ParseState,
    stack: ScopeStack,
}

#[derive(Default)]
struct Cache {
    /// `checkpoints[k]` is the state before line `k * CHECKPOINT_EVERY`.
    checkpoints: Vec<Checkpoint>,
    lines: HashMap<usize, Vec<Span<'static>>>,
}

/// A syntect-backed [`Highlighter`] for YAML or JSON.
pub struct SyntaxHighlighter {
    syntax: &'static SyntaxReference,
    theme: SyntaxTheme,
    cache: RefCell<Cache>,
}

impl SyntaxHighlighter {
    /// A highlighter for `lang` styled from `theme`. Returns `None` only if the
    /// bundled syntax pack lacks the language (it does not).
    pub fn new(lang: Language, theme: &Theme) -> Option<Self> {
        let syntax = syntax_set().find_syntax_by_extension(lang.extension())?;
        Some(Self {
            syntax,
            theme: SyntaxTheme::from_theme(theme),
            cache: RefCell::new(Cache::default()),
        })
    }

    /// Number of rendered lines currently cached (tests, diagnostics).
    pub fn cached_lines(&self) -> usize {
        self.cache.borrow().lines.len()
    }

    fn plain(&self, line: &str) -> Vec<Span<'static>> {
        vec![Span::styled(
            line.to_owned(),
            self.theme.style(TokenClass::Text),
        )]
    }

    /// Tokenise one line with the running state; returns styled spans.
    fn run_line(&self, state: &mut Checkpoint, line: &str) -> Vec<Span<'static>> {
        let set = syntax_set();
        let mut with_nl = String::with_capacity(line.len() + 1);
        with_nl.push_str(line);
        with_nl.push('\n');
        let Ok(ops) = state.parse.parse_line(&with_nl, set) else {
            return self.plain(line);
        };
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut pos = 0usize;
        let mut push = |from: usize, to: usize, stack: &ScopeStack| {
            let to = to.min(line.len());
            if from >= to || !line.is_char_boundary(from) || !line.is_char_boundary(to) {
                return;
            }
            let style = self.theme.style(classify(stack.as_slice()));
            match spans.last_mut() {
                Some(last) if last.style == style => {
                    last.content.to_mut().push_str(&line[from..to]);
                }
                _ => spans.push(Span::styled(line[from..to].to_owned(), style)),
            }
        };
        for (at, op) in ops {
            push(pos, at, &state.stack);
            pos = pos.max(at);
            if state.stack.apply(&op).is_err() {
                // A malformed pop: keep going with whatever stack we have.
                let _ = ScopeStackOp::Noop;
            }
        }
        push(pos, line.len(), &state.stack);
        if spans.is_empty() {
            spans.push(Span::raw(String::new()));
        }
        spans
    }

    fn highlight_line_at(&self, index: usize, lines: &[String]) -> Vec<Span<'static>> {
        let Some(target) = lines.get(index) else {
            return Vec::new();
        };
        let mut cache = self.cache.borrow_mut();
        if let Some(hit) = cache.lines.get(&index) {
            return hit.clone();
        }
        if cache.lines.len() >= MAX_CACHED_LINES {
            cache.lines.clear();
        }
        if cache.checkpoints.is_empty() {
            cache.checkpoints.push(Checkpoint {
                parse: ParseState::new(self.syntax),
                stack: ScopeStack::new(),
            });
        }
        let k = (index / CHECKPOINT_EVERY).min(cache.checkpoints.len() - 1);
        let mut state = cache.checkpoints[k].clone();
        let mut result = Vec::new();
        #[expect(clippy::needless_range_loop, reason = "`i` is also the line number")]
        for i in k * CHECKPOINT_EVERY..=index {
            if i > 0 && i % CHECKPOINT_EVERY == 0 && cache.checkpoints.len() == i / CHECKPOINT_EVERY
            {
                cache.checkpoints.push(state.clone());
            }
            let spans = self.run_line(&mut state, &lines[i]);
            if i == index {
                result.clone_from(&spans);
            }
            cache.lines.insert(i, spans);
        }
        debug_assert_eq!(
            result.iter().map(|s| s.content.len()).sum::<usize>(),
            target.len()
        );
        result
    }
}

impl Highlighter for SyntaxHighlighter {
    fn highlight(&self, line: &str) -> Vec<Span<'static>> {
        // Context-free path: parse the line on its own.
        let mut state = Checkpoint {
            parse: ParseState::new(self.syntax),
            stack: ScopeStack::new(),
        };
        self.run_line(&mut state, line)
    }

    fn highlight_at(&self, index: usize, lines: &[String]) -> Vec<Span<'static>> {
        self.highlight_line_at(index, lines)
    }

    fn reset(&self) {
        *self.cache.borrow_mut() = Cache::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::Component;
    use crate::detail::DetailView;
    use crate::keymap::Keymap;
    use k9rs_core::Action;
    use std::sync::Arc;

    const YAML: &str = "# a pod\napiVersion: v1\nkind: Pod\nmetadata:\n  name: \"nginx\"\n  labels: {app: web}\n  annotations:\n    note: |\n      multi: line\n      block\nspec:\n  replicas: 3\n  paused: false\n  containers:\n  - name: nginx\n    image: nginx:1.27\n    args: [\"-x\", 'y']\n    base: &base\n      a: 1\n    ref: *base\n";

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_owned).collect()
    }

    fn describe(spans: &[Span<'static>], th: &SyntaxTheme) -> String {
        const CLASSES: [(TokenClass, char); 9] = [
            (TokenClass::Key, 'K'),
            (TokenClass::Colon, ':'),
            (TokenClass::Punct, 'p'),
            (TokenClass::String, 's'),
            (TokenClass::Number, 'n'),
            (TokenClass::Constant, 'c'),
            (TokenClass::Comment, '#'),
            (TokenClass::Anchor, '&'),
            (TokenClass::Text, '_'),
        ];
        let mut out = String::new();
        for s in spans {
            let tag = CLASSES
                .iter()
                .find(|(c, _)| th.style(*c) == s.style)
                .map_or('?', |(_, t)| *t);
            out.push(tag);
            out.push('[');
            out.push_str(&s.content);
            out.push(']');
        }
        out
    }

    /// `K` key, `:` colon, `p` punctuation, `s` string, `n` number, `c` constant,
    /// `#` comment, `&` anchor, `_` text.
    #[test]
    fn detected_yaml_and_json_are_tokenised() {
        let theme = Theme::default();
        let th = SyntaxTheme::from_theme(&theme);
        let json = "{\"name\": \"nginx\", \"n\": 3, \"ok\": true, \"l\": [null]}";
        for (text, language, expected) in [
            (
                YAML,
                Language::Yaml,
                &[
                    (0, "#[# a pod]"),
                    (4, r#"_[  ]K[name]:[:]_[ ]:["]s[nginx]:["]"#),
                    (5, "_[  ]K[labels]:[:]_[ ]:[{]K[app]:[:]_[ ]s[web]:[}]"),
                    // Inside a block scalar `multi:` is not a key.
                    (8, "s[      multi: line]"),
                    (11, "_[  ]K[replicas]:[:]_[ ]n[3]"),
                    (12, "_[  ]K[paused]:[:]_[ ]c[false]"),
                    (14, "_[  ]:[-]_[ ]K[name]:[:]_[ ]s[nginx]"),
                    (17, "_[    ]K[base]:[:]_[ ]:[&]&[base]"),
                    (19, "_[    ]K[ref]:[:]_[ ]:[*]&[base]"),
                ][..],
            ),
            (
                json,
                Language::Json,
                &[(
                    0,
                    r#":[{]K["name"]:[:]_[ ]:["]s[nginx]:[",]_[ ]K["n"]:[:]_[ ]n[3]:[,]_[ ]K["ok"]:[:]_[ ]c[true]:[,]_[ ]K["l"]:[:]_[ ]:[[]c[null]:[]}]"#,
                )],
            ),
        ] {
            assert_eq!(Language::detect(text), language);
            let h = SyntaxHighlighter::new(language, &theme).unwrap();
            let ls = lines(text);
            for &(i, spans) in expected {
                assert_eq!(describe(&h.highlight_at(i, &ls), &th), spans, "line {i}");
            }
        }
    }

    #[test]
    fn spans_concatenate_to_line() {
        let h = SyntaxHighlighter::new(Language::Yaml, &Theme::default()).unwrap();
        let ls = lines(YAML);
        for (i, l) in ls.iter().enumerate() {
            let joined: String = h
                .highlight_at(i, &ls)
                .iter()
                .map(|s| s.content.as_ref())
                .collect();
            assert_eq!(&joined, l);
        }
        // Unicode.
        h.reset();
        let u = lines("名前: \"héllo\"\n");
        let joined: String = h
            .highlight_at(0, &u)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(joined, u[0]);
    }

    #[test]
    fn jumping_around_uses_checkpoints_and_the_cache() {
        let h = SyntaxHighlighter::new(Language::Yaml, &Theme::default()).unwrap();
        let big: Vec<String> = (0..200).map(|i| format!("k{i}: v{i}")).collect();
        let a = h.highlight_at(150, &big);
        assert_eq!(
            h.cache.borrow().checkpoints.len(),
            150 / CHECKPOINT_EVERY + 1
        );
        let n = h.cached_lines();
        assert_eq!(h.highlight_at(150, &big), a);
        assert_eq!(h.cached_lines(), n, "second call is a cache hit");
        // Jumping back from a checkpoint equals walking from the top.
        let fresh = SyntaxHighlighter::new(Language::Yaml, &Theme::default()).unwrap();
        assert_eq!(h.highlight_at(40, &big), fresh.highlight_at(40, &big));
        h.reset();
        assert_eq!(h.cached_lines(), 0);
    }

    #[test]
    fn skin_colours_override_palette() {
        let t = Theme {
            yaml_key: Some(Style::new().fg(Color::Rgb(1, 2, 3))),
            ..Theme::default()
        };
        let st = SyntaxTheme::from_theme(&t);
        assert_eq!(st.style(TokenClass::Key).fg, Some(Color::Rgb(1, 2, 3)));
        assert_ne!(
            SyntaxTheme::from_theme(&Theme {
                variant: Variant::Light,
                ..Theme::default()
            })
            .style(TokenClass::Key),
            SyntaxTheme::from_theme(&Theme::default()).style(TokenClass::Key)
        );
    }

    #[test]
    fn detail_view_renders_highlighted_yaml_under_the_search() {
        let theme = Theme::default();
        let h = SyntaxHighlighter::new(Language::Yaml, &theme).unwrap();
        let mut v =
            DetailView::new("yaml", YAML, Arc::new(Keymap::detail())).with_highlighter(Box::new(h));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 6)).unwrap();
        term.draw(|f| v.draw(f, f.area())).unwrap();
        let b = term.backend().buffer();
        // `kind` key is cyan, `Pod` value is green.
        assert_eq!(b[(0, 2)].fg, Color::Cyan);
        assert_eq!(b[(6, 2)].fg, Color::Green);
        v.handle_action(&Action::SetFilter("pod".into()));
        term.draw(|f| v.draw(f, f.area())).unwrap();
        // The current match ("# a pod") is painted over the syntax colours.
        assert_eq!(term.backend().buffer()[(4, 0)].bg, Color::LightRed);
    }

    #[test]
    #[ignore = "benchmark"]
    fn load_cost() {
        let t = std::time::Instant::now();
        let _ = syntax_set();
        let load = t.elapsed();
        let h = SyntaxHighlighter::new(Language::Yaml, &Theme::default()).unwrap();
        let t = std::time::Instant::now();
        let _ = h.highlight_at(0, &lines(YAML));
        println!(
            "syntax set load: {load:?}, first yaml line: {:?}",
            t.elapsed()
        );
    }
}
