//! [`PaletteDialog`]: the command palette, a fuzzy-searchable list.

use k9rs_core::{Key, KeyCode};
use k9rs_filter::FilterSpec;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::dialog::{Dialog, DialogEvent, DialogValue};
use crate::theme::Theme;

/// Score bonus per step of recency; the most recent item gets [`RECENT_STEPS`].
const RECENT_BONUS: u32 = 4;
const RECENT_STEPS: usize = 8;
const WIDTH: u16 = 76;
const HEIGHT: u16 = 20;

/// One entry of the palette.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaletteItem {
    /// What it is: `resource`, `context`, `action`, …
    pub group: &'static str,
    /// The text shown and searched.
    pub label: String,
    /// Extra searchable text shown after the label (short names, …).
    pub detail: String,
    /// The key that does the same, e.g. `<ctrl-d>`; empty if there is none.
    pub key: String,
    /// How recently it was used: `0` is the latest, `None` not at all.
    pub recency: Option<usize>,
    /// Refused to this user: drawn greyed out.
    pub denied: bool,
}

/// Indices of the items matching `query`, best first. An empty query lists
/// recently used items first and keeps the given order otherwise.
pub fn rank(items: &[PaletteItem], query: &str) -> Vec<usize> {
    let bonus = |i: &PaletteItem| {
        i.recency.map_or(0, |r| {
            u32::try_from(RECENT_STEPS.saturating_sub(r)).unwrap_or(0) * RECENT_BONUS
        })
    };
    let query = query.trim();
    if query.is_empty() {
        let mut all: Vec<usize> = (0..items.len()).collect();
        all.sort_by_key(|&i| items[i].recency.unwrap_or(usize::MAX));
        return all;
    }
    let Ok(spec) = FilterSpec::parse(&format!("~{query}")) else {
        return Vec::new();
    };
    let labels = std::collections::BTreeMap::new();
    let score = |text: &str| spec.matches_row(text, &labels).map(|m| m.score);
    let mut hits: Vec<(u32, usize, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let best = score(&format!("{} {}", it.label, it.detail))?;
            Some((best + bonus(it), it.label.len(), i))
        })
        .collect();
    // Higher score, then the shorter label.
    hits.sort_by_key(|&(s, len, i)| (std::cmp::Reverse(s), len, i));
    hits.into_iter().map(|(.., i)| i).collect()
}

/// The palette: type to search, ↑/↓ (or ctrl-p/ctrl-n) to move, Enter to run.
/// Answers [`DialogValue::Picked`] with the index into the items it was given.
#[derive(Debug, Clone)]
pub struct PaletteDialog {
    items: Vec<PaletteItem>,
    query: String,
    hits: Vec<usize>,
    selected: usize,
    theme: Theme,
}

impl PaletteDialog {
    /// A palette over `items`.
    pub fn new(items: Vec<PaletteItem>) -> Self {
        let hits = rank(&items, "");
        Self {
            items,
            query: String::new(),
            hits,
            selected: 0,
            theme: Theme::default(),
        }
    }

    /// The highlighted item.
    pub fn selected(&self) -> Option<&PaletteItem> {
        self.hits.get(self.selected).map(|&i| &self.items[i])
    }

    fn search(&mut self) {
        self.hits = rank(&self.items, &self.query);
        self.selected = 0;
    }
}

impl Dialog for PaletteDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        let last = self.hits.len().saturating_sub(1);
        match (key.code, key.ctrl) {
            (KeyCode::Esc, _) => return DialogEvent::Cancel,
            (KeyCode::Enter, _) => {
                if let Some(&i) = self.hits.get(self.selected) {
                    return DialogEvent::Submit(DialogValue::Picked(i));
                }
            }
            (KeyCode::Up, _) | (KeyCode::Char('p'), true) => {
                self.selected = self.selected.saturating_sub(1);
            }
            (KeyCode::Down, _) | (KeyCode::Char('n'), true) => {
                self.selected = (self.selected + 1).min(last);
            }
            (KeyCode::Backspace, _) => {
                self.query.pop();
                self.search();
            }
            (KeyCode::Char('u'), true) => {
                self.query.clear();
                self.search();
            }
            (KeyCode::Char(c), false) if !key.alt => {
                self.query.push(c);
                self.search();
            }
            _ => {}
        }
        DialogEvent::Pending
    }

    fn handle_paste(&mut self, text: &str) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.search();
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let t = &self.theme;
        let width = WIDTH.min(area.width);
        let height = HEIGHT.min(area.height);
        let rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let rows = usize::from(height.saturating_sub(3));
        let first = (self.selected + 1).saturating_sub(rows);
        let inner = usize::from(width.saturating_sub(2));
        let mut lines = vec![Line::from(Span::styled(
            format!("> {}_", self.query),
            t.dialog_field,
        ))];
        for (n, &i) in self.hits.iter().enumerate().skip(first).take(rows) {
            let it = &self.items[i];
            let on = n == self.selected;
            let mark = if on { "> " } else { "  " };
            let mut left = format!("{mark}{:<10}{}", it.group, it.label);
            if !it.detail.is_empty() {
                left = format!("{left}  ({})", it.detail);
            }
            let room = inner.saturating_sub(it.key.chars().count() + 1);
            let left: String = left.chars().take(room).collect();
            let text = format!("{left:<room$} {}", it.key);
            let style = if on {
                t.dialog_button_focus
            } else if it.denied {
                t.dialog_label.add_modifier(Modifier::DIM)
            } else {
                t.dialog_label
            };
            lines.push(Line::from(Span::styled(text, style)));
        }
        if self.hits.is_empty() {
            lines.push(Line::from(Span::styled("  no matches", t.dialog_label)));
        }
        let block = Block::new()
            .borders(Borders::ALL)
            .border_style(t.border_focus)
            .title(Span::styled(" Command palette ", t.title))
            .style(t.dialog);
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(lines).block(block), rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, detail: &str) -> PaletteItem {
        PaletteItem {
            group: "resource",
            label: label.into(),
            detail: detail.into(),
            ..PaletteItem::default()
        }
    }

    #[test]
    fn fuzzy_search_finds_and_recency_ranks() {
        let mut items = vec![
            item("daemonsets", "ds"),
            item("deployments", "deploy"),
            item("pods", "po"),
        ];
        assert_eq!(rank(&items, "dpl"), [1]);
        assert_eq!(rank(&items, ""), [0, 1, 2]);
        items[2].recency = Some(0);
        assert_eq!(rank(&items, ""), [2, 0, 1]);
    }

    #[test]
    fn enter_answers_with_the_original_index() {
        let mut d = PaletteDialog::new(vec![item("pods", ""), item("deployments", "")]);
        for c in "dpl".chars() {
            d.handle_key(&Key::new(KeyCode::Char(c)));
        }
        assert_eq!(
            d.handle_key(&Key::new(KeyCode::Enter)),
            DialogEvent::Submit(DialogValue::Picked(1))
        );
    }
}
