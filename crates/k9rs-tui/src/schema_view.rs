//! [`SchemaView`]: `kubectl explain` as a browsable tree. The fields of one
//! object are listed above the documentation of the one under the cursor;
//! Enter goes into a field, Backspace and Esc go up, and `/` searches field
//! names below the current object.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use k9rs_core::{Action, KeyCode};
use k9rs_resources::explain::{Field, Schema};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use crate::component::{Component, KeyHint};
use crate::theme::Theme;

/// Rows moved by page up and down before the view was ever drawn.
const PAGE: usize = 10;
/// Most lines of the current object's own description, above the list.
const HEADER: usize = 3;

/// What is listed: a field of the current object, or a search result.
#[derive(Debug)]
struct Item {
    /// Path from the kind.
    path: Vec<String>,
    field: Field,
}

#[derive(Debug)]
enum State {
    Loading,
    Ready(Box<Schema>),
    Failed(String),
}

/// A schema browser for one kind.
#[derive(Debug)]
pub struct SchemaView {
    /// The kind as typed: `deployments.apps`.
    kind: String,
    state: State,
    /// Where we are, below the kind.
    path: Vec<String>,
    items: Vec<Item>,
    cursor: usize,
    offset: usize,
    filter: String,
    page: usize,
    theme: Theme,
}

impl SchemaView {
    /// A view of `kind` that waits for its schema, to open at `path`.
    pub fn loading(kind: impl Into<String>, path: Vec<String>) -> Self {
        Self {
            kind: kind.into(),
            state: State::Loading,
            path,
            items: Vec::new(),
            cursor: 0,
            offset: 0,
            filter: String::new(),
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

    /// The schema has arrived, or why it cannot be shown. A path that the
    /// schema does not have is cut back to the part it has; the returned
    /// message says so.
    pub fn set_schema(&mut self, schema: Result<Schema, String>) -> Option<String> {
        let schema = match schema {
            Ok(s) => s,
            Err(e) => {
                self.state = State::Failed(e);
                return None;
            }
        };
        let mut wrong = None;
        while !self.path.is_empty() && schema.describe(&self.path).is_none() {
            wrong = Some(format!("no field {}", self.path.join(".")));
            self.path.pop();
        }
        self.state = State::Ready(Box::new(schema));
        // A path that ends in a scalar is shown selected among its siblings.
        let leaf = match &self.state {
            State::Ready(s) if s.fields(&self.path).is_empty() => self.path.pop(),
            _ => None,
        };
        self.relist();
        if let Some(leaf) = leaf {
            self.select(&leaf);
        }
        wrong
    }

    fn relist(&mut self) {
        let State::Ready(schema) = &self.state else {
            return;
        };
        self.items = if self.filter.is_empty() {
            schema
                .fields(&self.path)
                .into_iter()
                .map(|field| {
                    let mut path = self.path.clone();
                    path.push(field.name.clone());
                    Item { path, field }
                })
                .collect()
        } else {
            schema
                .search(&self.path, &self.filter)
                .into_iter()
                .map(|(path, field)| Item { path, field })
                .collect()
        };
        self.cursor = 0;
        self.offset = 0;
    }

    fn select(&mut self, name: &str) {
        if let Some(i) = self.items.iter().position(|i| i.field.name == name) {
            self.cursor = i;
        }
    }

    fn move_by(&mut self, delta: isize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.items.len().saturating_sub(1));
    }

    /// Enter: into the object, or (from a search) to where the field is.
    fn enter(&mut self) {
        let Some(item) = self.items.get(self.cursor) else {
            return;
        };
        let searched = !self.filter.is_empty();
        if !item.field.expandable && !searched {
            return;
        }
        let mut path = item.path.clone();
        let leaf = (!item.field.expandable).then(|| path.pop()).flatten();
        self.path = path;
        self.filter.clear();
        self.relist();
        if let Some(leaf) = leaf {
            self.select(&leaf);
        }
    }

    fn up(&mut self) {
        if !self.filter.is_empty() {
            self.filter.clear();
            self.relist();
        } else if let Some(from) = self.path.pop() {
            self.relist();
            self.select(&from);
        }
    }

    /// `deployments.apps.spec.template`.
    fn location(&self) -> String {
        std::iter::once(self.kind.as_str())
            .chain(self.path.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(".")
    }

    fn row(&self, item: &Item, selected: bool, width: usize) -> Line<'static> {
        let below = item.path[self.path.len().min(item.path.len())..].join(".");
        let marker = if item.field.expandable { "▸ " } else { "  " };
        let required = if item.field.required {
            " -required-"
        } else {
            ""
        };
        let name = format!("{marker}{below:<width$}");
        let line = Line::from(vec![
            Span::raw(name),
            Span::raw(format!("  <{}>", item.field.type_name)),
            Span::styled(required, Style::default().add_modifier(Modifier::BOLD)),
        ]);
        if selected {
            line.style(self.theme.selected)
        } else {
            line
        }
    }

    /// The documentation under the list.
    fn documentation(&self) -> Vec<Line<'static>> {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let Some(item) = self.items.get(self.cursor) else {
            return Vec::new();
        };
        let f = &item.field;
        let mut lines = vec![Line::from(vec![
            Span::styled(item.path.join("."), bold),
            Span::raw(format!("  <{}>", f.type_name)),
            Span::raw(if f.required { "  -required-" } else { "" }),
        ])];
        if !f.enum_values.is_empty() {
            lines.push(Line::raw(format!("enum: {}", f.enum_values.join(", "))));
        }
        if let Some(d) = &f.default {
            lines.push(Line::raw(format!("default: {d}")));
        }
        lines.push(Line::raw(""));
        lines.extend(f.description.lines().map(|l| Line::raw(l.to_owned())));
        lines
    }

    fn message(&self, frame: &mut Frame, area: Rect, text: String) {
        let p = Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .style(self.theme.body);
        frame.render_widget(p, area);
    }
}

impl Component for SchemaView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::SetFilter(text) => {
                if *text != self.filter {
                    self.filter.clone_from(text);
                    self.relist();
                }
                vec![Action::Render]
            }
            Action::Key(key) if !key.ctrl && !key.alt => {
                let page = isize::try_from(self.page).unwrap_or(1);
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
                    KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
                    KeyCode::PageDown => self.move_by(page),
                    KeyCode::PageUp => self.move_by(-page),
                    KeyCode::Char('g') | KeyCode::Home => self.cursor = 0,
                    KeyCode::Char('G') | KeyCode::End => self.move_by(isize::MAX),
                    KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.enter(),
                    KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') | KeyCode::Esc => {
                        self.up();
                    }
                    _ => return Vec::new(),
                }
                vec![Action::Render]
            }
            _ => Vec::new(),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        match &self.state {
            State::Loading => return self.message(frame, area, "reading the schema…".into()),
            State::Failed(e) => return self.message(frame, area, e.clone()),
            State::Ready(_) => {}
        }
        // What the current object is, then its fields, then the documentation
        // of the one under the cursor.
        let about_this = match &self.state {
            State::Ready(s) => s.describe(&self.path).unwrap_or_default().1,
            _ => String::new(),
        };
        // An estimate is enough: word wrapping may hide the end of a long one.
        let width = usize::from(area.width).max(1);
        let lines: usize = about_this
            .lines()
            .map(|l| l.chars().count().div_ceil(width).max(1))
            .sum();
        let lines = lines.min(HEADER);
        let header = Paragraph::new(about_this)
            .wrap(Wrap { trim: false })
            .style(self.theme.body);
        let [top, area] = Layout::vertical([
            Constraint::Length(u16::try_from(lines).unwrap_or(0)),
            Constraint::Min(0),
        ])
        .areas(area);
        frame.render_widget(header, top);
        // The list takes what it needs, up to 60 %; the rest documents.
        let wanted = u16::try_from(self.items.len()).unwrap_or(u16::MAX).max(1);
        let most = u16::try_from(u32::from(area.height) * 3 / 5).unwrap_or(area.height);
        let [list, about] =
            Layout::vertical([Constraint::Length(wanted.min(most)), Constraint::Min(0)])
                .areas(area);
        let height = usize::from(list.height);
        self.page = height.max(1);
        self.cursor = self.cursor.min(self.items.len().saturating_sub(1));
        self.offset = self.offset.min(self.cursor);
        if height > 0 && self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        if self.items.is_empty() {
            let text = if self.filter.is_empty() {
                "no fields"
            } else {
                "no field name matches"
            };
            self.message(frame, list, text.to_owned());
        } else {
            let shown = self.items.iter().skip(self.offset).take(height);
            let width = shown
                .clone()
                .map(|i| {
                    i.path[self.path.len().min(i.path.len())..]
                        .join(".")
                        .chars()
                        .count()
                })
                .max()
                .unwrap_or(0);
            let lines: Vec<Line<'static>> = shown
                .enumerate()
                .map(|(i, item)| self.row(item, i + self.offset == self.cursor, width))
                .collect();
            frame.render_widget(Paragraph::new(lines).style(self.theme.body), list);
        }
        let docs = Paragraph::new(self.documentation())
            .wrap(Wrap { trim: false })
            .style(self.theme.body)
            .block(Block::new().borders(Borders::TOP));
        frame.render_widget(docs, about);
    }

    fn title(&self) -> String {
        format!("explain {}", self.location())
    }

    fn hints(&self) -> Vec<KeyHint> {
        vec![
            KeyHint::new("enter", "into"),
            KeyHint::new("backspace", "up"),
            KeyHint::new("/", "search fields"),
        ]
    }

    /// Esc goes up before it closes the view; an active search is cleared by
    /// the shell first.
    fn owns_escape(&self) -> bool {
        matches!(self.state, State::Ready(_)) && self.filter.is_empty() && !self.path.is_empty()
    }

    fn filter_text(&self) -> Option<String> {
        Some(self.filter.clone())
    }
}

/// A [`SchemaView`] that is also filled from outside the view stack.
#[derive(Debug, Clone)]
pub struct SharedSchema(Arc<Mutex<SchemaView>>);

impl SharedSchema {
    /// Wrap a view.
    #[must_use]
    pub fn new(view: SchemaView) -> Self {
        Self(Arc::new(Mutex::new(view)))
    }

    /// The view.
    pub fn lock(&self) -> MutexGuard<'_, SchemaView> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Component for SharedSchema {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.lock().handle_action(action)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.lock().draw(frame, area);
    }

    fn title(&self) -> String {
        self.lock().title()
    }

    fn hints(&self) -> Vec<KeyHint> {
        self.lock().hints()
    }

    fn owns_escape(&self) -> bool {
        self.lock().owns_escape()
    }

    fn filter_text(&self) -> Option<String> {
        self.lock().filter_text()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::Key;
    use k9rs_testkit::render_to_string;
    use serde_json::json;

    fn view(path: &str) -> SchemaView {
        let doc = json!({"components": {"schemas": {
            "x.Widget": {
                "x-kubernetes-group-version-kind": [{"group": "", "version": "v1", "kind": "Widget"}],
                "properties": {
                    "kind": {"type": "string", "description": "What it is."},
                    "spec": {"allOf": [{"$ref": "#/components/schemas/x.Spec"}]}}},
            "x.Spec": {"required": ["color"], "properties": {
                "color": {"type": "string", "enum": ["red", "blue"], "default": "red",
                          "description": "The paint."}}}
        }}});
        let schema = Schema::for_kind(Arc::new(doc), "", "v1", "Widget").expect("schema");
        let path = path.split('.').filter(|s| !s.is_empty());
        let mut v = SchemaView::loading("widgets", path.map(str::to_owned).collect());
        v.set_schema(Ok(schema));
        v
    }

    fn press(v: &mut SchemaView, code: KeyCode) {
        v.handle_action(&Action::Key(Key::new(code)));
    }

    fn screen(v: &mut SchemaView) -> String {
        render_to_string(60, 12, |f| v.draw(f, f.area()))
    }

    #[test]
    fn descends_and_comes_back() {
        let mut v = view("");
        assert!(screen(&mut v).contains("▸ spec  <Spec>"));
        press(&mut v, KeyCode::Char('j'));
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.title(), "explain widgets.spec");
        assert!(v.owns_escape());
        let text = screen(&mut v);
        for want in [
            "color  <string> -required-",
            "enum: red, blue",
            "default: \"red\"",
            "The paint.",
        ] {
            assert!(text.contains(want), "{want} not in\n{text}");
        }
        press(&mut v, KeyCode::Backspace);
        assert_eq!(v.title(), "explain widgets");
        assert!(!v.owns_escape());
        assert!(screen(&mut v).contains("spec  <Spec>"));
    }

    #[test]
    fn searches_field_names_below_and_jumps_there() {
        let mut v = view("");
        v.handle_action(&Action::SetFilter("colo".into()));
        assert!(screen(&mut v).contains("spec.color  <string>"));
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.title(), "explain widgets.spec");
        assert_eq!(v.filter_text().as_deref(), Some(""));
    }

    #[test]
    fn opens_at_a_path_and_reports_a_wrong_one() {
        assert_eq!(view("spec.color").title(), "explain widgets.spec");
        assert_eq!(view("spec.nope").title(), "explain widgets.spec");
        let mut v = SchemaView::loading("widgets", vec![]);
        assert!(screen(&mut v).contains("reading the schema"));
        v.set_schema(Err("forbidden".into()));
        assert!(screen(&mut v).contains("forbidden"));
    }
}
