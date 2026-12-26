//! First-run import preview: a checkbox list of [`ImportPlan`] items.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use k9rs_config::import::{ImportItem, ImportPlan};
use k9rs_core::{Action, KeyCode};
use k9rs_tui::Component;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};

/// What the user decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Import these item indices.
    Import(BTreeSet<usize>),
    /// Skip the import (`q`/Esc).
    Skip,
}

/// Shared slot the result is written to.
pub type Outcome = Rc<RefCell<Option<Decision>>>;

/// One display line of an item.
pub fn describe(item: &ImportItem) -> String {
    format!(
        "{:?}: {} ({:?})",
        item.kind,
        item.source.display(),
        item.action
    )
}

/// What the screen asks, and what ticking a kubeconfig does.
const HEADING: &str = "Import your k9s setup into k9rs? (k9s's files are not changed)\n\
    A ticked kubeconfig is listed by path in k9rs.kubeconfigs: k9rs then reads the listed\n\
    files instead of ~/.kube/config. $KUBECONFIG and --kubeconfig still take precedence.";

/// The preview screen.
pub struct ImportPreview {
    items: Vec<(String, bool)>,
    selected: BTreeSet<usize>,
    state: ListState,
    outcome: Outcome,
}

impl ImportPreview {
    /// Build the preview for `plan`; writes into `outcome` when finished.
    pub fn new(plan: &ImportPlan, outcome: Outcome) -> Self {
        let mut state = ListState::default();
        state.select(Some(0));
        Self {
            items: plan
                .items
                .iter()
                .map(|i| (describe(i), i.importable()))
                .collect(),
            selected: plan.default_selection(),
            state,
            outcome,
        }
    }

    /// Currently ticked indices.
    pub fn selection(&self) -> &BTreeSet<usize> {
        &self.selected
    }
}

impl Component for ImportPreview {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        let Action::Key(k) = action else {
            return Vec::new();
        };
        let n = self.items.len();
        let cur = self.state.selected().unwrap_or(0);
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.state.select(Some(cur.saturating_sub(1))),
            KeyCode::Down | KeyCode::Char('j') => {
                self.state.select(Some((cur + 1).min(n.saturating_sub(1))));
            }
            KeyCode::Char(' ') if self.items.get(cur).is_some_and(|i| i.1) => {
                if !self.selected.remove(&cur) {
                    self.selected.insert(cur);
                }
            }
            KeyCode::Char('a') => {
                self.selected = (0..n).filter(|i| self.items[*i].1).collect();
            }
            KeyCode::Char('n') => self.selected.clear(),
            KeyCode::Enter => {
                *self.outcome.borrow_mut() = Some(Decision::Import(self.selected.clone()));
                return vec![Action::Quit];
            }
            KeyCode::Char('q') | KeyCode::Esc => {
                *self.outcome.borrow_mut() = Some(Decision::Skip);
                return vec![Action::Quit];
            }
            _ => return Vec::new(),
        }
        vec![Action::Render]
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(HEADING).style(Style::new().add_modifier(Modifier::BOLD)),
            head,
        );
        let list = List::new(self.items.iter().enumerate().map(|(i, (text, ok))| {
            let mark = if !ok {
                "[-]"
            } else if self.selected.contains(&i) {
                "[x]"
            } else {
                "[ ]"
            };
            ListItem::new(format!("{mark} {text}"))
        }))
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(list, body, &mut self.state);
        frame.render_widget(
            Paragraph::new(
                "<space> toggle  <a> all  <n> none  <enter> import  <q> skip (--no-import: never ask)",
            ),
            foot,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_config::import::{Action as ImportAction, ItemKind};
    use k9rs_core::Key;

    fn plan() -> ImportPlan {
        let item = |a| ImportItem {
            kind: ItemKind::Aliases,
            source: "/a".into(),
            dest: "/b".into(),
            action: a,
            warnings: vec![],
        };
        ImportPlan {
            items: vec![
                item(ImportAction::Create),
                item(ImportAction::Skip("x".into())),
            ],
            ..ImportPlan::default()
        }
    }

    #[test]
    fn toggle_and_confirm() {
        let out: Outcome = Rc::default();
        let mut p = ImportPreview::new(&plan(), out.clone());
        assert_eq!(p.selection().len(), 1);
        p.handle_action(&Action::Key(Key::new(KeyCode::Char(' '))));
        assert!(p.selection().is_empty());
        // The skipped second item cannot be ticked, alone or with "all".
        p.handle_action(&Action::Key(Key::new(KeyCode::Down)));
        p.handle_action(&Action::Key(Key::new(KeyCode::Char(' '))));
        assert!(p.selection().is_empty());
        p.handle_action(&Action::Key(Key::new(KeyCode::Char('a'))));
        let q = p.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        assert_eq!(q, vec![Action::Quit]);
        assert_eq!(*out.borrow(), Some(Decision::Import(BTreeSet::from([0]))));
    }
}
