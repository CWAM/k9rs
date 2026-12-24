//! The bottom-line prompts: `:` command and `/` filter.

use k9rs_core::{Action, Key, KeyCode};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

const HISTORY_CAP: usize = 100;

/// Which prompt is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    /// `:` — Enter emits [`Action::Command`].
    Command,
    /// `/` — every edit emits [`Action::SetFilter`].
    Filter,
}

impl PromptMode {
    fn glyph(self) -> char {
        match self {
            Self::Command => ':',
            Self::Filter => '/',
        }
    }
}

/// Command history with shell-like ↑/↓ navigation.
#[derive(Debug, Clone, Default)]
pub struct History {
    items: Vec<String>,
    /// Position while browsing; `items.len()` means "the draft".
    cursor: usize,
    draft: String,
}

impl History {
    /// Remember an entry (consecutive duplicates and empties are skipped).
    pub fn push(&mut self, entry: &str) {
        if !entry.is_empty() && self.items.last().map(String::as_str) != Some(entry) {
            self.items.push(entry.to_owned());
            if self.items.len() > HISTORY_CAP {
                self.items.remove(0);
            }
        }
        self.reset();
    }

    /// Start a fresh browse.
    pub fn reset(&mut self) {
        self.cursor = self.items.len();
        self.draft.clear();
    }

    /// Older entry; `current` is saved as the draft on the first step.
    pub fn older(&mut self, current: &str) -> Option<&str> {
        if self.cursor == self.items.len() {
            current.clone_into(&mut self.draft);
        }
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.items.get(self.cursor).map(String::as_str)
    }

    /// Newer entry, ending at the saved draft.
    pub fn newer(&mut self) -> Option<&str> {
        if self.cursor >= self.items.len() {
            return None;
        }
        self.cursor += 1;
        if self.cursor == self.items.len() {
            Some(self.draft.as_str())
        } else {
            self.items.get(self.cursor).map(String::as_str)
        }
    }

    /// Entries, oldest first.
    pub fn entries(&self) -> &[String] {
        &self.items
    }
}

/// Both prompts in one component (only one is open at a time).
#[derive(Debug, Clone, Default)]
pub struct Prompt {
    mode: Option<PromptMode>,
    input: String,
    /// Cursor as a char index.
    cursor: usize,
    commands: History,
    filters: History,
    completions: Vec<String>,
    /// What [`Prompt::set_saved_filters`] put into the filter history.
    saved: Vec<String>,
    /// `(prefix, next candidate index)` while cycling with Tab.
    tab: Option<(String, usize)>,
}

impl Prompt {
    /// A closed prompt.
    pub fn new() -> Self {
        Self::default()
    }

    /// Supply the words Tab completes in command mode (resource aliases, …).
    pub fn set_completions(&mut self, words: Vec<String>) {
        self.completions = words;
    }

    /// Saved filters of the current view: ↑/↓ recall them (the latest saved
    /// first), after the filters typed since.
    pub fn set_saved_filters(&mut self, saved: &[String]) {
        let typed = std::mem::take(&mut self.filters.items);
        let old = std::mem::replace(&mut self.saved, saved.to_vec());
        let kept = typed
            .into_iter()
            .filter(|t| !saved.contains(t) && !old.contains(t));
        for f in saved.iter().cloned().chain(kept).collect::<Vec<_>>() {
            self.filters.push(&f);
        }
    }

    /// Open a prompt. Filter mode starts with `initial` (the current filter).
    pub fn open(&mut self, mode: PromptMode, initial: &str) {
        self.mode = Some(mode);
        initial.clone_into(&mut self.input);
        self.cursor = self.input.chars().count();
        self.tab = None;
        self.history_mut().reset();
    }

    /// The open mode, if any. While `Some`, the prompt owns all keyboard input.
    pub fn mode(&self) -> Option<PromptMode> {
        self.mode
    }

    /// True while a prompt is open.
    pub fn is_active(&self) -> bool {
        self.mode.is_some()
    }

    /// Current text.
    pub fn text(&self) -> &str {
        &self.input
    }

    /// History of the given mode.
    pub fn history(&self, mode: PromptMode) -> &History {
        match mode {
            PromptMode::Command => &self.commands,
            PromptMode::Filter => &self.filters,
        }
    }

    fn history_mut(&mut self) -> &mut History {
        match self.mode {
            Some(PromptMode::Filter) => &mut self.filters,
            _ => &mut self.commands,
        }
    }

    /// First completion that extends the input (command mode only).
    fn suggestion(&self) -> Option<&str> {
        if self.mode != Some(PromptMode::Command) || self.input.is_empty() {
            return None;
        }
        let lower = self.input.to_lowercase();
        self.completions
            .iter()
            .find(|c| c.to_lowercase().starts_with(&lower) && c.len() > self.input.len())
            .map(String::as_str)
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_idx)
            .map_or(self.input.len(), |(i, _)| i)
    }

    fn edited(&mut self) -> Vec<Action> {
        self.tab = None;
        self.history_mut().reset_browse_only();
        if self.mode == Some(PromptMode::Filter) {
            vec![Action::SetFilter(self.input.clone())]
        } else {
            vec![Action::Render]
        }
    }

    fn set_input(&mut self, text: &str) {
        text.clone_into(&mut self.input);
        self.cursor = self.input.chars().count();
        self.tab = None;
    }

    fn complete(&mut self) {
        let (prefix, idx) = self.tab.take().unwrap_or_else(|| (self.input.clone(), 0));
        let lower = prefix.to_lowercase();
        let matches: Vec<&String> = self
            .completions
            .iter()
            .filter(|c| c.to_lowercase().starts_with(&lower))
            .collect();
        if matches.is_empty() {
            return;
        }
        let pick = matches[idx % matches.len()].clone();
        self.input = pick;
        self.cursor = self.input.chars().count();
        self.tab = Some((prefix, idx + 1));
    }

    /// Handle a key while open. Returns follow-up actions.
    pub fn handle_key(&mut self, key: &Key) -> Vec<Action> {
        let Some(mode) = self.mode else {
            return Vec::new();
        };
        let len = self.input.chars().count();
        match (key.code, key.ctrl, key.alt) {
            (KeyCode::Esc, _, _) => {
                self.mode = None;
                self.input_cleared();
                if mode == PromptMode::Filter {
                    vec![Action::SetFilter(String::new()), Action::Render]
                } else {
                    vec![Action::Render]
                }
            }
            (KeyCode::Enter, _, _) => {
                let text = std::mem::take(&mut self.input);
                self.mode = None;
                self.cursor = 0;
                match mode {
                    PromptMode::Command => {
                        let text = text.trim().to_owned();
                        self.commands.push(&text);
                        if text.is_empty() {
                            vec![Action::Render]
                        } else {
                            vec![Action::Command(text), Action::Render]
                        }
                    }
                    PromptMode::Filter => {
                        self.filters.push(&text);
                        vec![Action::SetFilter(text), Action::Render]
                    }
                }
            }
            (KeyCode::Tab, _, _) if mode == PromptMode::Command => {
                self.complete();
                vec![Action::Render]
            }
            (KeyCode::Up, _, _) => {
                let cur = self.input.clone();
                if let Some(s) = self.history_mut().older(&cur).map(str::to_owned) {
                    self.set_input(&s);
                }
                self.after_history(mode)
            }
            (KeyCode::Down, _, _) => {
                if let Some(s) = self.history_mut().newer().map(str::to_owned) {
                    self.set_input(&s);
                }
                self.after_history(mode)
            }
            (KeyCode::Left, _, _) => {
                self.cursor = self.cursor.saturating_sub(1);
                vec![Action::Render]
            }
            (KeyCode::Right, _, _) => {
                if self.cursor < len {
                    self.cursor += 1;
                } else if let Some(s) = self.suggestion().map(str::to_owned) {
                    // Accept the ghost suggestion, like fish/k9s.
                    self.set_input(&s);
                }
                vec![Action::Render]
            }
            (KeyCode::Home, _, _) | (KeyCode::Char('a'), true, _) => {
                self.cursor = 0;
                vec![Action::Render]
            }
            (KeyCode::End, _, _) | (KeyCode::Char('e'), true, _) => {
                self.cursor = len;
                vec![Action::Render]
            }
            (KeyCode::Backspace, _, _) => {
                if self.cursor > 0 {
                    let at = self.byte_at(self.cursor - 1);
                    self.input.remove(at);
                    self.cursor -= 1;
                }
                self.edited()
            }
            (KeyCode::Char('u'), true, _) => {
                let at = self.byte_at(self.cursor);
                self.input.drain(..at);
                self.cursor = 0;
                self.edited()
            }
            (KeyCode::Char('w'), true, _) => {
                let at = self.byte_at(self.cursor);
                let head = self.input[..at].trim_end();
                let cut = head.rfind(' ').map_or(0, |i| i + 1);
                self.input.drain(cut..at);
                self.cursor = self.input[..cut].chars().count();
                self.edited()
            }
            (KeyCode::Char(c), false, false) => {
                self.insert(&c.to_string());
                self.edited()
            }
            _ => Vec::new(),
        }
    }

    fn after_history(&mut self, mode: PromptMode) -> Vec<Action> {
        if mode == PromptMode::Filter {
            vec![Action::SetFilter(self.input.clone())]
        } else {
            vec![Action::Render]
        }
    }

    fn input_cleared(&mut self) {
        self.input.clear();
        self.cursor = 0;
        self.tab = None;
    }

    fn insert(&mut self, text: &str) {
        let at = self.byte_at(self.cursor);
        self.input.insert_str(at, text);
        self.cursor += text.chars().count();
    }

    /// Bracketed paste: inserted at the cursor, newlines become spaces.
    pub fn handle_paste(&mut self, text: &str) -> Vec<Action> {
        if !self.is_active() {
            return Vec::new();
        }
        let clean: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.insert(clean.trim());
        self.edited()
    }

    /// Draw the prompt line.
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let Some(mode) = self.mode else { return };
        let ghost = self
            .suggestion()
            .map(|s| s[self.input.len()..].to_owned())
            .unwrap_or_default();
        let line = Line::from(vec![
            // The mode marker takes the colour of a focused border.
            Span::styled(
                mode.glyph().to_string(),
                theme.prompt.patch(theme.border_focus),
            ),
            Span::styled(self.input.clone(), theme.prompt),
            Span::styled(ghost, theme.prompt_ghost),
        ]);
        frame.render_widget(Paragraph::new(line), area);
        let before = &self.input[..self.byte_at(self.cursor)];
        let x = area.x + 1 + u16::try_from(before.width()).unwrap_or(0);
        frame.set_cursor_position(Position::new(x.min(area.right().saturating_sub(1)), area.y));
    }
}

impl History {
    /// Editing leaves browse mode but keeps the saved entries.
    fn reset_browse_only(&mut self) {
        self.cursor = self.items.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_testkit::render_to_string;

    fn key(c: char) -> Key {
        Key::new(KeyCode::Char(c))
    }
    fn code(c: KeyCode) -> Key {
        Key::new(c)
    }
    fn type_str(p: &mut Prompt, s: &str) {
        for c in s.chars() {
            p.handle_key(&key(c));
        }
    }
    fn words() -> Vec<String> {
        ["pods", "deployments", "services", "po", "pv"]
            .map(String::from)
            .to_vec()
    }

    #[test]
    fn enter_emits_command_and_records_history() {
        let mut p = Prompt::new();
        p.open(PromptMode::Command, "");
        type_str(&mut p, "pods");
        let out = p.handle_key(&code(KeyCode::Enter));
        assert_eq!(out[0], Action::Command("pods".into()));
        assert!(!p.is_active());
        assert_eq!(p.history(PromptMode::Command).entries(), ["pods"]);
    }

    #[test]
    fn esc_cancels_without_command() {
        let mut p = Prompt::new();
        p.open(PromptMode::Command, "");
        type_str(&mut p, "xx");
        let out = p.handle_key(&code(KeyCode::Esc));
        assert!(!out.iter().any(|a| matches!(a, Action::Command(_))));
        assert!(!p.is_active());
        assert!(p.history(PromptMode::Command).entries().is_empty());
    }

    #[test]
    fn history_up_down_restores_draft() {
        let mut p = Prompt::new();
        for cmd in ["pods", "svc", "svc", "nodes"] {
            p.open(PromptMode::Command, "");
            type_str(&mut p, cmd);
            p.handle_key(&code(KeyCode::Enter));
        }
        assert_eq!(
            p.history(PromptMode::Command).entries(),
            ["pods", "svc", "nodes"]
        );
        p.open(PromptMode::Command, "");
        type_str(&mut p, "dr");
        p.handle_key(&code(KeyCode::Up));
        assert_eq!(p.text(), "nodes");
        p.handle_key(&code(KeyCode::Up));
        p.handle_key(&code(KeyCode::Up));
        assert_eq!(p.text(), "pods");
        p.handle_key(&code(KeyCode::Up));
        assert_eq!(p.text(), "pods"); // at the oldest
        p.handle_key(&code(KeyCode::Down));
        assert_eq!(p.text(), "svc");
        p.handle_key(&code(KeyCode::Down));
        p.handle_key(&code(KeyCode::Down));
        assert_eq!(p.text(), "dr"); // draft restored
    }

    #[test]
    fn tab_completes_and_cycles() {
        let mut p = Prompt::new();
        p.set_completions(words());
        p.open(PromptMode::Command, "");
        type_str(&mut p, "p");
        p.handle_key(&code(KeyCode::Tab));
        assert_eq!(p.text(), "pods");
        p.handle_key(&code(KeyCode::Tab));
        assert_eq!(p.text(), "po");
        p.handle_key(&code(KeyCode::Tab));
        assert_eq!(p.text(), "pv");
        p.handle_key(&code(KeyCode::Tab));
        assert_eq!(p.text(), "pods");
        // typing resets the cycle
        p.handle_key(&key('x'));
        p.handle_key(&code(KeyCode::Tab));
        assert_eq!(p.text(), "podsx");
    }

    #[test]
    fn filter_is_live() {
        let mut p = Prompt::new();
        p.open(PromptMode::Filter, "");
        let a = p.handle_key(&key('n'));
        assert_eq!(a, vec![Action::SetFilter("n".into())]);
        let a = p.handle_key(&key('g'));
        assert_eq!(a, vec![Action::SetFilter("ng".into())]);
        let a = p.handle_key(&code(KeyCode::Backspace));
        assert_eq!(a, vec![Action::SetFilter("n".into())]);
        let a = p.handle_key(&code(KeyCode::Esc));
        assert_eq!(a[0], Action::SetFilter(String::new()));
    }

    #[test]
    fn editing_cursor_and_unicode() {
        let mut p = Prompt::new();
        p.open(PromptMode::Filter, "");
        type_str(&mut p, "héllo");
        p.handle_key(&code(KeyCode::Left));
        p.handle_key(&code(KeyCode::Backspace));
        assert_eq!(p.text(), "hélo");
        p.handle_key(&Key::ctrl('u'));
        assert_eq!(p.text(), "o");
        p.handle_key(&code(KeyCode::End));
        type_str(&mut p, " foo bar");
        p.handle_key(&Key::ctrl('w'));
        assert_eq!(p.text(), "o foo ");
    }

    #[test]
    fn paste_goes_into_open_prompt_only() {
        let mut p = Prompt::new();
        assert!(p.handle_paste("x").is_empty());
        p.open(PromptMode::Filter, "");
        let a = p.handle_paste("foo\nbar\n");
        assert_eq!(p.text(), "foo bar");
        assert_eq!(a, vec![Action::SetFilter("foo bar".into())]);
    }

    #[test]
    fn command_prompt_with_completion_snapshot() {
        let mut p = Prompt::new();
        p.set_completions(words());
        p.open(PromptMode::Command, "");
        type_str(&mut p, "dep");
        let out = render_to_string(30, 1, |f| p.draw(f, f.area(), &Theme::default()));
        k9rs_testkit::insta::assert_snapshot!(out);
    }
}
