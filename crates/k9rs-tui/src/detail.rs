//! [`DetailView`]: a scrollable text viewer for YAML / describe output.

use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use k9rs_core::Action;
use k9rs_filter::find_literal;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::component::{Component, KeyHint};
use crate::input::MouseInput;
use crate::keymap::{KeyMatcher, Keymap, Lookup, ids};
use crate::theme::Theme;

/// Turns one line of text into styled spans (syntax highlighting plugs in here).
///
/// [`crate::syntax::SyntaxHighlighter`] is the syntect-backed implementation.
pub trait Highlighter {
    /// Styled spans for `line`. Concatenating the span contents must give `line`.
    fn highlight(&self, line: &str) -> Vec<Span<'static>>;

    /// Styled spans for line `index` of `lines`. Stateful highlighters (multi-line
    /// strings, block scalars) override this to use the preceding lines; the
    /// default ignores the context.
    fn highlight_at(&self, index: usize, lines: &[String]) -> Vec<Span<'static>> {
        lines
            .get(index)
            .map_or_else(Vec::new, |l| self.highlight(l))
    }

    /// The document changed: drop cached state.
    fn reset(&self) {}
}

const WHEEL_STEP: usize = 3;

/// New content of a live [`DetailView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailUpdate {
    /// A new title, or `None` to keep it.
    pub title: Option<String>,
    /// The text.
    pub text: String,
    /// One `(marker, label)` per line (empty: no gutter).
    pub gutter: Vec<(char, String)>,
}

#[derive(Debug, Default)]
struct FeedSlot {
    pending: Option<DetailUpdate>,
    text: Option<String>,
}

/// Where a task publishes new content for a [`DetailView`] (see
/// [`DetailView::with_feed`]). The view takes the newest update before it next
/// draws, keeping its scroll position and search; after publishing, send
/// [`Action::Render`].
#[derive(Debug, Clone, Default)]
pub struct DetailFeed(Arc<Mutex<FeedSlot>>);

impl DetailFeed {
    fn lock(&self) -> MutexGuard<'_, FeedSlot> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replace the content.
    pub fn publish(&self, update: DetailUpdate) {
        let mut slot = self.lock();
        slot.text = Some(update.text.clone());
        let title = slot.pending.take().and_then(|p| p.title);
        slot.pending = Some(DetailUpdate {
            title: update.title.clone().or(title),
            ..update
        });
    }

    /// The text published last, if any (what "copy" should copy).
    pub fn text(&self) -> Option<String> {
        self.lock().text.clone()
    }

    fn take(&self) -> Option<DetailUpdate> {
        self.lock().pending.take()
    }
}

/// Scrollable text with search (`SetFilter` is the query), `n`/`N` to move
/// between matches and a wrap toggle.
pub struct DetailView {
    title: String,
    lines: Vec<String>,
    scroll: usize,
    hscroll: u16,
    wrap: bool,
    query: String,
    /// `(line, byte range)`, ordered.
    matches: Vec<(usize, Range<usize>)>,
    current: Option<usize>,
    highlighter: Option<Box<dyn Highlighter>>,
    theme: Theme,
    gutter: Vec<(char, String)>,
    keymap: Arc<Keymap>,
    matcher: KeyMatcher,
    height: usize,
    feed: Option<DetailFeed>,
}

impl DetailView {
    /// A viewer over `text`.
    pub fn new(title: impl Into<String>, text: &str, keymap: Arc<Keymap>) -> Self {
        Self {
            title: title.into(),
            lines: text.lines().map(str::to_owned).collect(),
            scroll: 0,
            hscroll: 0,
            wrap: false,
            query: String::new(),
            matches: Vec::new(),
            current: None,
            highlighter: None,
            theme: Theme::default(),
            gutter: Vec::new(),
            keymap,
            matcher: KeyMatcher::new(),
            height: 0,
            feed: None,
        }
    }

    /// Plug in a syntax highlighter.
    pub fn with_highlighter(mut self, h: Box<dyn Highlighter>) -> Self {
        self.highlighter = Some(h);
        self
    }

    /// Replace the theme.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Show a diff gutter: one `(marker, line number)` per line of text. `+`,
    /// `-` and `~` take the theme's ok, error and warn colours.
    #[must_use]
    pub fn with_gutter(mut self, gutter: Vec<(char, String)>) -> Self {
        self.gutter = gutter;
        self
    }

    /// Take later content from `feed`.
    #[must_use]
    pub fn with_feed(mut self, feed: DetailFeed) -> Self {
        self.feed = Some(feed);
        self
    }

    /// Apply what the feed published since the last look, without moving the
    /// view: a search match further up or down does not pull it away.
    fn apply_feed(&mut self) {
        let Some(update) = self.feed.as_ref().and_then(DetailFeed::take) else {
            return;
        };
        if let Some(title) = update.title {
            self.title = title;
        }
        let scroll = self.scroll;
        self.set_text(&update.text);
        self.gutter = update.gutter;
        self.scroll = scroll.min(self.max_scroll());
    }

    /// Replace the text (keeps the search query).
    pub fn set_text(&mut self, text: &str) {
        self.lines = text.lines().map(str::to_owned).collect();
        self.gutter.clear();
        if let Some(h) = &self.highlighter {
            h.reset();
        }
        self.scroll = self.scroll.min(self.max_scroll());
        self.recompute_matches();
    }

    /// First visible line.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Whether lines wrap.
    pub fn is_wrapped(&self) -> bool {
        self.wrap
    }

    /// Number of search matches.
    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    /// 0-based index of the current match.
    pub fn current_match(&self) -> Option<usize> {
        self.current
    }

    fn max_scroll(&self) -> usize {
        if self.wrap {
            self.lines.len().saturating_sub(1)
        } else {
            self.lines.len().saturating_sub(self.height.max(1))
        }
    }

    fn scroll_by(&mut self, delta: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(self.max_scroll());
    }

    fn recompute_matches(&mut self) {
        self.matches = self
            .lines
            .iter()
            .enumerate()
            .flat_map(|(i, l)| {
                find_literal(l, &self.query)
                    .into_iter()
                    .map(move |r| (i, r))
            })
            .collect();
        self.current = if self.matches.is_empty() {
            None
        } else {
            // First match at or after the top of the screen, else wrap to the first.
            Some(
                self.matches
                    .iter()
                    .position(|(l, _)| *l >= self.scroll)
                    .unwrap_or(0),
            )
        };
        self.reveal_current();
    }

    fn reveal_current(&mut self) {
        let Some(i) = self.current else { return };
        let line = self.matches[i].0;
        let h = self.height.max(1);
        if line < self.scroll || line >= self.scroll + h {
            self.scroll = line.saturating_sub(h / 3).min(self.max_scroll());
        }
    }

    fn step_match(&mut self, forward: bool) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        let cur = self.current.unwrap_or(0);
        self.current = Some(if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        });
        self.reveal_current();
    }

    fn do_action(&mut self, id: &str) -> Vec<Action> {
        let page = isize::try_from(self.height.max(1)).unwrap_or(isize::MAX);
        match id {
            ids::UP => self.scroll_by(-1),
            ids::DOWN => self.scroll_by(1),
            ids::TOP => self.scroll = 0,
            ids::BOTTOM => self.scroll = self.max_scroll(),
            ids::PAGE_UP => self.scroll_by(-page),
            ids::PAGE_DOWN => self.scroll_by(page),
            ids::HALF_UP => self.scroll_by(-(page / 2).max(1)),
            ids::HALF_DOWN => self.scroll_by((page / 2).max(1)),
            ids::LEFT => self.hscroll = self.hscroll.saturating_sub(4),
            ids::RIGHT => self.hscroll = self.hscroll.saturating_add(4),
            ids::TOGGLE_WIDE => {
                self.wrap = !self.wrap;
                self.hscroll = 0;
                self.scroll = self.scroll.min(self.max_scroll());
            }
            ids::SEARCH_NEXT => self.step_match(true),
            ids::SEARCH_PREV => self.step_match(false),
            _ => return Vec::new(),
        }
        vec![Action::Render]
    }

    fn line_spans(&self, i: usize) -> Vec<Span<'static>> {
        let text = &self.lines[i];
        let base = self.highlighter.as_ref().map_or_else(
            || vec![Span::raw(text.clone())],
            |h| h.highlight_at(i, &self.lines),
        );
        let start = self.matches.partition_point(|(l, _)| *l < i);
        let ranges: Vec<(Range<usize>, bool)> = self.matches[start..]
            .iter()
            .enumerate()
            .take_while(|(_, (l, _))| *l == i)
            .map(|(k, (_, r))| (r.clone(), self.current == Some(start + k)))
            .collect();
        let mut spans = overlay(base, &ranges, self.theme.match_, self.theme.match_current);
        if !self.gutter.is_empty() {
            spans.insert(0, self.gutter_span(i));
        }
        spans
    }

    fn gutter_span(&self, i: usize) -> Span<'static> {
        let width = self.gutter.iter().map(|(_, n)| n.len()).max().unwrap_or(0);
        let (mark, no) = self
            .gutter
            .get(i)
            .map_or((' ', ""), |(m, n)| (*m, n.as_str()));
        let style = match mark {
            '+' => self.theme.row_ok,
            '-' => self.theme.row_error,
            '~' => self.theme.row_warn,
            _ => Style::default(),
        };
        let gap = if width == 0 { "" } else { " " };
        Span::styled(format!("{mark}{gap}{no:>width$} "), style)
    }
}

/// Patch `hl`/`cur` styles over byte ranges of already-styled spans.
fn overlay(
    spans: Vec<Span<'static>>,
    ranges: &[(Range<usize>, bool)],
    hl: Style,
    cur: Style,
) -> Vec<Span<'static>> {
    if ranges.is_empty() {
        return spans;
    }
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut pos = 0usize;
    for span in spans {
        let mut run = String::new();
        let mut run_style = span.style;
        for ch in span.content.chars() {
            let hit = ranges.iter().find(|(r, _)| r.start <= pos && pos < r.end);
            let st = match hit {
                Some((_, true)) => span.style.patch(cur),
                Some((_, false)) => span.style.patch(hl),
                None => span.style,
            };
            if st != run_style && !run.is_empty() {
                out.push(Span::styled(std::mem::take(&mut run), run_style));
            }
            run_style = st;
            run.push(ch);
            pos += ch.len_utf8();
        }
        if !run.is_empty() {
            out.push(Span::styled(run, run_style));
        }
    }
    out
}

impl Component for DetailView {
    fn replace_text(&mut self, text: &str) -> bool {
        self.set_text(text);
        true
    }

    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.apply_feed();
        match action {
            Action::SetFilter(q) => {
                self.query.clone_from(q);
                self.recompute_matches();
                vec![Action::Render]
            }
            Action::Key(k) => match self.matcher.feed(&self.keymap, *k) {
                Lookup::Action(id) => self.do_action(&id),
                Lookup::Pending | Lookup::None => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.apply_feed();
        self.height = usize::from(area.height);
        self.scroll = self.scroll.min(self.max_scroll());
        let end = (self.scroll + self.height).min(self.lines.len());
        let lines: Vec<Line<'static>> = (self.scroll..end)
            .map(|i| Line::from(self.line_spans(i)))
            .collect();
        let mut p = Paragraph::new(lines).style(self.theme.body);
        if self.wrap {
            p = p.wrap(Wrap { trim: false });
        } else {
            p = p.scroll((0, self.hscroll));
        }
        frame.render_widget(p, area);
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        match event {
            MouseInput::ScrollUp => self.scroll_by(-isize::try_from(WHEEL_STEP).unwrap_or(3)),
            MouseInput::ScrollDown => self.scroll_by(isize::try_from(WHEEL_STEP).unwrap_or(3)),
            MouseInput::Click { .. } => return Vec::new(),
        }
        vec![Action::Render]
    }

    fn title(&self) -> String {
        if self.query.is_empty() {
            self.title.clone()
        } else if let Some(c) = self.current {
            format!(
                "{} /{} ({}/{})",
                self.title,
                self.query,
                c + 1,
                self.matches.len()
            )
        } else {
            format!("{} /{} (0)", self.title, self.query)
        }
    }

    /// `yaml ns/name /query (1/3)`: the object highlighted, the search and
    /// its count in the skin's filter and counter styles.
    fn frame_title(&self, theme: &Theme) -> Option<Line<'static>> {
        let part = |text: String, style| Span::styled(text, theme.title.patch(style));
        let mut spans = match self.title.split_once(' ') {
            Some((kind, object)) => vec![
                part(format!("{kind} "), theme.title),
                part(object.to_owned(), theme.title_highlight),
            ],
            None => vec![part(self.title.clone(), theme.title)],
        };
        if !self.query.is_empty() {
            let found = self.current.map_or_else(
                || "(0)".to_owned(),
                |c| format!("({}/{})", c + 1, self.matches.len()),
            );
            spans.push(part(format!(" /{}", self.query), theme.title_filter));
            spans.push(part(format!(" {found}"), theme.title_counter));
        }
        Some(Line::from(spans))
    }

    fn hints(&self) -> Vec<KeyHint> {
        let key = |id: &str| {
            self.keymap
                .keys_for(id)
                .first()
                .map_or_else(String::new, ToString::to_string)
        };
        vec![
            KeyHint::new(key(ids::FILTER), "search"),
            KeyHint::new(key(ids::SEARCH_NEXT), "next"),
            KeyHint::new(key(ids::SEARCH_PREV), "prev"),
            KeyHint::new(key(ids::TOGGLE_WIDE), "wrap"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{Key, KeyCode};
    use k9rs_testkit::render_to_string;
    use ratatui::style::Color;

    #[test]
    fn gutter_prefixes_and_colours_lines() {
        let mut v = DetailView::new("d", "a: 1\nb: 2", Arc::new(Keymap::detail()))
            .with_gutter(vec![('+', "1".into()), (' ', "2".into())]);
        let screen = render_to_string(20, 2, |f| v.draw(f, f.area()));
        assert!(screen.contains("+ 1 a: 1"), "{screen}");
        assert!(screen.contains("  2 b: 2"), "{screen}");
        assert_eq!(v.line_spans(0)[0].style, Theme::default().row_ok);
    }

    const YAML: &str = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: nginx\n  namespace: default\nspec:\n  containers:\n  - name: nginx\n    image: nginx:1.27\n  restartPolicy: Always\n";

    fn view() -> DetailView {
        DetailView::new("yaml", YAML, Arc::new(Keymap::detail()))
    }

    fn press(v: &mut DetailView, c: char) {
        v.handle_action(&Action::Key(Key::new(KeyCode::Char(c))));
    }

    fn draw(v: &mut DetailView, w: u16, h: u16) -> String {
        render_to_string(w, h, |f| v.draw(f, f.area()))
    }

    #[test]
    fn search_highlight_snapshot() {
        let mut v = view();
        draw(&mut v, 30, 6);
        v.handle_action(&Action::SetFilter("nginx".into()));
        assert_eq!(v.match_count(), 3);
        assert_eq!(v.current_match(), Some(0));
        k9rs_testkit::insta::assert_snapshot!(draw(&mut v, 30, 6));
        assert_eq!(v.title(), "yaml /nginx (1/3)");
    }

    #[test]
    fn highlight_styles_applied() {
        let mut v = view();
        draw(&mut v, 30, 6);
        v.handle_action(&Action::SetFilter("kind".into()));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 6)).unwrap();
        term.draw(|f| v.draw(f, f.area())).unwrap();
        // "kind" on line 1 is the current match (light red background).
        assert_eq!(term.backend().buffer()[(0, 1)].bg, Color::LightRed);
        assert_eq!(term.backend().buffer()[(0, 0)].bg, Color::Reset);
    }

    #[test]
    fn n_and_shift_n_cycle_and_scroll() {
        let mut v = view();
        draw(&mut v, 30, 3);
        v.handle_action(&Action::SetFilter("nginx".into()));
        press(&mut v, 'n');
        assert_eq!(v.current_match(), Some(1));
        press(&mut v, 'n');
        assert_eq!(v.current_match(), Some(2));
        press(&mut v, 'n');
        assert_eq!(v.current_match(), Some(0)); // wraps
        press(&mut v, 'N');
        assert_eq!(v.current_match(), Some(2));
        // match on line 8 must be on screen (3-line viewport)
        assert!(v.scroll() <= 8 && 8 < v.scroll() + 3);
        // no match: n is a no-op
        v.handle_action(&Action::SetFilter("zzz".into()));
        press(&mut v, 'n');
        assert_eq!(v.current_match(), None);
    }

    #[test]
    fn feed_updates_keep_the_scroll_position_and_search() {
        let feed = DetailFeed::default();
        let text = (0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut v = DetailView::new("t", &text, Arc::new(Keymap::k9s())).with_feed(feed.clone());
        let _ = render_to_string(20, 4, |f| v.draw(f, f.area()));
        v.handle_action(&Action::SetFilter("line 1".into()));
        v.scroll_by(8);
        let at = v.scroll();
        feed.publish(DetailUpdate {
            title: Some("t (changed)".into()),
            text: text.replace("line 9", "line nine"),
            gutter: vec![('+', "me".into()); 20],
        });
        let out = render_to_string(20, 4, |f| v.draw(f, f.area()));
        assert_eq!(v.scroll(), at);
        assert!(out.contains("+ me line nine"), "{out}");
        assert!(v.title().starts_with("t (changed) /line 1"));
        assert_eq!(feed.text().map(|t| t.lines().count()), Some(20));
    }

    #[test]
    fn scrolling_clamps() {
        let mut v = view();
        draw(&mut v, 30, 4);
        press(&mut v, 'G');
        assert_eq!(v.scroll(), 6); // 10 lines - 4
        press(&mut v, 'j');
        assert_eq!(v.scroll(), 6);
        press(&mut v, 'g');
        assert_eq!(v.scroll(), 0);
        press(&mut v, 'k');
        assert_eq!(v.scroll(), 0);
        v.handle_action(&Action::Key(Key::ctrl('d')));
        assert_eq!(v.scroll(), 2);
    }

    #[test]
    fn wrap_toggle() {
        let mut v = DetailView::new("t", "aaaaaaaaaabbbbbbbbbb", Arc::new(Keymap::detail()));
        assert_eq!(draw(&mut v, 10, 2), "aaaaaaaaaa\n");
        press(&mut v, 'w');
        assert!(v.is_wrapped());
        assert_eq!(draw(&mut v, 10, 2), "aaaaaaaaaa\nbbbbbbbbbb");
    }

    struct Upper;
    impl Highlighter for Upper {
        fn highlight(&self, line: &str) -> Vec<Span<'static>> {
            vec![Span::styled(line.to_owned(), Style::new().fg(Color::Green))]
        }
    }

    #[test]
    fn highlighter_plugs_in_and_search_overlays() {
        let mut v = view().with_highlighter(Box::new(Upper));
        draw(&mut v, 30, 4);
        v.handle_action(&Action::SetFilter("pod".into()));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 4)).unwrap();
        term.draw(|f| v.draw(f, f.area())).unwrap();
        let b = term.backend().buffer();
        assert_eq!(b[(0, 0)].fg, Color::Green);
        assert_eq!(b[(6, 1)].bg, Color::LightRed); // "Pod"? smart-case: 'pod' matches "Pod"
    }
}
