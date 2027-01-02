//! [`FindingsView`]: leveled lines about one object, as the why and timeline
//! views show them. Each line is drawn in its level's skin colour, with a
//! mark that does not depend on colour; a line about another object ends in
//! `→`, and Enter on it emits [`Action::Select`] with that object.
//!
//! Text comes from the cluster: it is escaped before it is drawn.

// Idea from sofka (https://github.com/nklmilojevic/sofka, src/app/timeline.rs @ 91ad233),
// MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

use k9rs_core::{Action, KeyCode, escape_untrusted};
use k9rs_resources::why::{Finding, Level};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::component::{Component, KeyHint};
use crate::theme::Theme;

/// Rows moved by page up and down before the view was ever drawn.
const PAGE: usize = 10;

#[derive(Debug)]
enum State {
    Loading(String),
    Ready(Vec<Finding>),
    Failed(String),
}

/// Findings about one object.
#[derive(Debug)]
pub struct FindingsView {
    title: String,
    state: State,
    /// Shown when there are no lines.
    empty: String,
    cursor: usize,
    offset: usize,
    page: usize,
    theme: Theme,
}

/// The mark before a line of `level`: the level reads without colour too.
fn mark(level: Level) -> &'static str {
    match level {
        Level::Heading => "",
        Level::Info => "· ",
        Level::Good => "✓ ",
        Level::Warn => "! ",
        Level::Critical => "✗ ",
        Level::Evidence => "» ",
    }
}

impl FindingsView {
    /// A view titled `title` that waits for its lines; `loading` says what
    /// it is waiting for.
    pub fn loading(title: impl Into<String>, loading: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            state: State::Loading(loading.into()),
            empty: String::new(),
            cursor: 0,
            offset: 0,
            page: PAGE,
            theme: Theme::default(),
        }
    }

    /// Use `theme`.
    #[must_use]
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// What to say when there are no lines.
    #[must_use]
    pub fn with_empty(mut self, text: impl Into<String>) -> Self {
        self.empty = text.into();
        self
    }

    /// Show `lines`; the cursor stays where it was, as far as it can.
    pub fn set(&mut self, lines: Vec<Finding>) {
        self.cursor = self.cursor.min(lines.len().saturating_sub(1));
        self.state = State::Ready(lines);
    }

    /// Say why there is nothing to show.
    pub fn fail(&mut self, why: impl Into<String>) {
        self.state = State::Failed(why.into());
    }

    /// Wait again, saying `what` for.
    pub fn reload(&mut self, what: impl Into<String>) {
        if !matches!(self.state, State::Ready(_)) {
            self.state = State::Loading(what.into());
        }
    }

    /// The lines shown, if they are there.
    pub fn lines(&self) -> &[Finding] {
        match &self.state {
            State::Ready(l) => l,
            _ => &[],
        }
    }

    fn move_by(&mut self, delta: isize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.lines().len().saturating_sub(1));
    }

    fn line(&self, f: &Finding, selected: bool) -> Line<'static> {
        let pad = "  ".repeat(usize::from(f.indent));
        let mut style = self.theme.level_style(f.level);
        if f.level == Level::Heading {
            style = style.add_modifier(Modifier::BOLD);
        }
        let mut spans = vec![
            Span::raw(pad),
            Span::styled(mark(f.level), style),
            Span::styled(escape_untrusted(&f.text).into_owned(), style),
        ];
        if f.target.is_some() {
            spans.push(Span::styled(" →", self.theme.key));
        }
        let line = Line::from(spans);
        if selected {
            line.style(self.theme.selected)
        } else {
            line
        }
    }

    fn message(&self, frame: &mut Frame, area: Rect, text: &str) {
        let p = Paragraph::new(escape_untrusted(text).into_owned())
            .wrap(Wrap { trim: false })
            .style(self.theme.body);
        frame.render_widget(p, area);
    }
}

impl Component for FindingsView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        let Action::Key(key) = action else {
            return Vec::new();
        };
        if key.ctrl || key.alt {
            return Vec::new();
        }
        let page = isize::try_from(self.page).unwrap_or(1);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::Char('g') | KeyCode::Home => self.cursor = 0,
            KeyCode::Char('G') | KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Enter => {
                let target = self.lines().get(self.cursor).and_then(|f| f.target.clone());
                return target.map(Action::Select).into_iter().collect();
            }
            _ => return Vec::new(),
        }
        vec![Action::Render]
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let lines = match &self.state {
            State::Loading(what) => return self.message(frame, area, what),
            State::Failed(why) => return self.message(frame, area, why),
            State::Ready(lines) => lines,
        };
        if lines.is_empty() {
            return self.message(frame, area, &self.empty);
        }
        let height = usize::from(area.height);
        self.page = height.max(1);
        self.cursor = self.cursor.min(lines.len().saturating_sub(1));
        self.offset = self.offset.min(self.cursor);
        if height > 0 && self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        let shown: Vec<Line<'static>> = lines
            .iter()
            .enumerate()
            .skip(self.offset)
            .take(height)
            .map(|(i, f)| self.line(f, i == self.cursor))
            .collect();
        frame.render_widget(Paragraph::new(shown).style(self.theme.body), area);
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn hints(&self) -> Vec<KeyHint> {
        let mut hints = vec![KeyHint::new("j/k", "move")];
        if self.lines().iter().any(|f| f.target.is_some()) {
            hints.push(KeyHint::new("enter", "open →"));
        }
        hints
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{Gvr, Key, ObjectKey};
    use k9rs_testkit::render_to_string;

    fn screen(v: &mut FindingsView) -> String {
        render_to_string(70, 12, |f| v.draw(f, f.area()))
    }

    fn press(v: &mut FindingsView, code: KeyCode) -> Vec<Action> {
        v.handle_action(&Action::Key(Key::new(code)))
    }

    fn pod(name: &str) -> ObjectKey {
        ObjectKey::new(Gvr::pods(), Some("shop".into()), name)
    }

    /// What the why view shows for a failing deployment.
    fn deployment() -> Vec<Finding> {
        vec![
            Finding::new(
                0,
                Level::Critical,
                "Deployment web: want 3 replicas got 2 available",
            ),
            Finding::new(0, Level::Heading, "Rollout"),
            Finding::new(1, Level::Warn, "desired 3, updated 3, ready 2, available 2"),
            Finding::new(
                1,
                Level::Critical,
                "Available: False — MinimumReplicasUnavailable",
            ),
            Finding::new(0, Level::Heading, "Blocking pods"),
            Finding::new(1, Level::Critical, "web-1  0/1  CrashLoopBackOff").to(pod("web-1")),
            Finding::new(
                2,
                Level::Critical,
                "app: CrashLoopBackOff, restarted 7 times",
            ),
            Finding::new(3, Level::Info, "last exit: Error (exit code 1), 5m ago"),
            Finding::new(0, Level::Heading, "Recent warnings"),
            Finding::new(
                1,
                Level::Evidence,
                "2m ago  BackOff: Back-off restarting failed container",
            ),
        ]
    }

    #[test]
    fn snapshot_why_deployment() {
        let mut v = FindingsView::loading("why(web)", "gathering evidence…");
        assert!(screen(&mut v).contains("gathering evidence…"));
        v.set(deployment());
        k9rs_testkit::insta::assert_snapshot!(screen(&mut v));
    }

    #[test]
    fn snapshot_why_pod() {
        let mut v = FindingsView::loading("why(web-1)", "…");
        v.set(vec![
            Finding::new(
                0,
                Level::Critical,
                "Pod web-1 is CrashLoopBackOff (0/1 ready)",
            ),
            Finding::new(0, Level::Heading, "Status"),
            Finding::new(1, Level::Info, "phase Running"),
            Finding::new(1, Level::Warn, "Ready: False — ContainersNotReady"),
            Finding::new(0, Level::Heading, "Containers"),
            Finding::new(
                1,
                Level::Critical,
                "app: CrashLoopBackOff, restarted 7 times",
            ),
            Finding::new(
                2,
                Level::Evidence,
                "back-off 5m0s restarting failed container=app",
            ),
            Finding::new(2, Level::Info, "last exit: Error (exit code 1), 5m ago"),
            Finding::new(0, Level::Heading, "Placement"),
            Finding::new(1, Level::Info, "node node-1"),
        ]);
        k9rs_testkit::insta::assert_snapshot!(screen(&mut v));
    }

    #[test]
    fn snapshot_timeline_with_entries() {
        let mut v = FindingsView::loading("timeline(web-1)", "…");
        v.set(vec![
            Finding::new(
                0,
                Level::Critical,
                "12:04:10  container app waiting: CrashLoopBackOff",
            ),
            Finding::new(
                0,
                Level::Warn,
                "12:04:09  container app restarted (Error), 7 restarts",
            ),
            Finding::new(0, Level::Warn, "12:01:00  not Ready (ContainersNotReady)"),
            Finding::new(0, Level::Good, "12:00:30  phase Pending → Running"),
            Finding::new(0, Level::Info, "12:00:01  created"),
        ]);
        k9rs_testkit::insta::assert_snapshot!(screen(&mut v));
    }

    #[test]
    fn snapshot_timeline_empty() {
        let empty = "No changes seen since 12:00:00. The timeline records what the views \
                     were watching while they were open.";
        let mut v = FindingsView::loading("timeline(web-1)", "…").with_empty(empty);
        v.set(Vec::new());
        k9rs_testkit::insta::assert_snapshot!(screen(&mut v));
    }

    #[test]
    fn enter_opens_the_object_a_line_points_at() {
        let mut v = FindingsView::loading("why(web)", "…");
        v.set(deployment());
        // A heading leads nowhere.
        assert_eq!(press(&mut v, KeyCode::Enter), []);
        for _ in 0..5 {
            press(&mut v, KeyCode::Char('j'));
        }
        assert_eq!(
            press(&mut v, KeyCode::Enter),
            [Action::Select(pod("web-1"))]
        );
        assert!(v.hints().iter().any(|h| h.desc.contains('→')));
        // New lines keep the cursor.
        v.set(deployment());
        assert_eq!(
            press(&mut v, KeyCode::Enter),
            [Action::Select(pod("web-1"))]
        );
        press(&mut v, KeyCode::Char('G'));
        press(&mut v, KeyCode::Char('j'));
        assert_eq!(press(&mut v, KeyCode::Enter), []);
    }

    #[test]
    fn cluster_text_is_escaped() {
        let mut v = FindingsView::loading("why(x)", "…");
        v.set(vec![Finding::new(
            0,
            Level::Evidence,
            "evil \u{1b}]52;c;AAAA\u{7} text",
        )]);
        let text = screen(&mut v);
        assert!(!text.contains('\u{1b}'), "{text}");
        assert!(text.contains("evil"), "{text}");
    }
}
