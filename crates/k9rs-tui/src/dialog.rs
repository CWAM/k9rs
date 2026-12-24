//! Modal dialogs: confirmation, typed-name confirmation, a small form and a
//! list picker.
//!
//! A dialog owns the keyboard while it is shown: the application routes every
//! key and every paste to it and acts on the [`DialogEvent`] it returns. Dialogs
//! never run anything themselves, so they are plain state machines that are easy
//! to test. Defaults are safe: [`ConfirmDialog`] starts on *No*,
//! [`TypeNameDialog`] only accepts the exact name, and an [`InputDialog`] that
//! guards something destructive ([`InputDialog::destructive`]) starts on
//! *Cancel*.

use std::sync::{Arc, Mutex, PoisonError};

use k9rs_config::state::ColumnLayout;
use k9rs_core::{Key, KeyCode};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

/// What a key press did to a dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogEvent {
    /// Still open.
    Pending,
    /// Dismissed without an answer (Esc, "No", "Cancel").
    Cancel,
    /// Answered.
    Submit(DialogValue),
}

/// The answer of a dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogValue {
    /// A confirmation (yes / typed name matched).
    Confirmed,
    /// Form values in field order: `(field name, value)`. Booleans are
    /// `"true"`/`"false"`, dropdowns the chosen option.
    Fields(Vec<(String, String)>),
    /// Index of the picked item.
    Picked(usize),
    /// The columns chosen; `None` asks for the default ones.
    Columns(Option<ColumnLayout>),
}

impl DialogValue {
    /// The value of form field `name`, if this is a [`DialogValue::Fields`].
    pub fn field(&self, name: &str) -> Option<&str> {
        match self {
            Self::Fields(f) => f.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str()),
            _ => None,
        }
    }
}

/// A modal dialog.
pub trait Dialog: Send + std::fmt::Debug {
    /// Handle a key press.
    fn handle_key(&mut self, key: &Key) -> DialogEvent;
    /// Handle bracketed-paste text. Only a focused text field takes it.
    fn handle_paste(&mut self, _text: &str) {}
    /// Adopt the application theme (the constructor used the default one).
    fn set_theme(&mut self, theme: &Theme);
    /// Draw centred in `area` (over whatever is below).
    fn draw(&mut self, frame: &mut Frame, area: Rect);
}

// ---------------------------------------------------------------- text field

/// A single-line text buffer with a cursor (in characters).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TextField {
    text: String,
    cursor: usize,
}

impl TextField {
    fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            cursor: text.chars().count(),
        }
    }

    fn byte(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }

    fn insert(&mut self, s: &str) {
        let at = self.byte(self.cursor);
        self.text.insert_str(at, s);
        self.cursor += s.chars().count();
    }

    /// Returns true when the key edited or moved within the text.
    fn handle_key(&mut self, key: &Key) -> bool {
        if key.alt {
            return false;
        }
        match key.code {
            KeyCode::Char('u') if key.ctrl => {
                self.text.clear();
                self.cursor = 0;
            }
            KeyCode::Char(c) if !key.ctrl => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace if self.cursor > 0 => {
                let (a, b) = (self.byte(self.cursor - 1), self.byte(self.cursor));
                self.text.replace_range(a..b, "");
                self.cursor -= 1;
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.chars().count()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.chars().count(),
            KeyCode::Backspace => {}
            _ => return false,
        }
        true
    }

    fn paste(&mut self, text: &str) {
        let one_line: String = text.chars().filter(|c| !c.is_control()).collect();
        self.insert(&one_line);
    }

    /// Display column of the cursor.
    fn cursor_col(&self) -> usize {
        self.text[..self.byte(self.cursor)].width()
    }
}

// ------------------------------------------------------------------- drawing

fn frame_area(area: Rect, lines: &[Line<'_>], min_w: u16) -> Rect {
    let content_w = lines.iter().map(Line::width).max().unwrap_or(0);
    let w = u16::try_from(content_w + 4)
        .unwrap_or(u16::MAX)
        .max(min_w)
        .min(area.width.saturating_sub(2).max(1));
    let h = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height.max(1));
    Rect {
        x: area.x + area.width.saturating_sub(w) / 2,
        y: area.y + area.height.saturating_sub(h) / 2,
        width: w.min(area.width),
        height: h,
    }
}

/// Draw the dialog box and return the inner (content) rectangle.
fn draw_box(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    lines: Vec<Line<'_>>,
    theme: &Theme,
) -> Rect {
    let rect = frame_area(area, &lines, 40);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border_focus)
        .title(Span::styled(format!(" {title} "), theme.title))
        .style(theme.dialog);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let inner = Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    };
    frame.render_widget(Paragraph::new(lines), inner);
    inner
}

fn button<'a>(label: &str, focused: bool, theme: &Theme) -> Span<'a> {
    let style = if focused {
        theme.dialog_button_focus
    } else {
        theme.dialog_button
    };
    Span::styled(format!(" {label} "), style)
}

fn text_lines(lines: &[String], theme: &Theme) -> Vec<Line<'static>> {
    lines
        .iter()
        .map(|l| Line::from(Span::styled(l.clone(), theme.dialog_label)))
        .collect()
}

// ------------------------------------------------------------------- confirm

/// Yes/No. Defaults to **No**: a stray `Enter` never confirms.
#[derive(Debug, Clone)]
pub struct ConfirmDialog {
    title: String,
    lines: Vec<String>,
    yes: bool,
    theme: Theme,
}

impl ConfirmDialog {
    /// A dialog titled `title` listing `lines` (the action and its targets).
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Self {
            title: title.into(),
            lines,
            yes: false,
            theme: Theme::default(),
        }
    }

    /// Use `theme`.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Is *Yes* focused?
    pub fn yes_focused(&self) -> bool {
        self.yes
    }
}

impl Dialog for ConfirmDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        if key.ctrl || key.alt {
            return DialogEvent::Pending;
        }
        let yes = || DialogEvent::Submit(DialogValue::Confirmed);
        match key.code {
            KeyCode::Char('y' | 'Y') => yes(),
            KeyCode::Tab | KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                self.yes = !self.yes;
                DialogEvent::Pending
            }
            // Enter answers whichever button has focus; the default is No.
            KeyCode::Enter if self.yes => yes(),
            KeyCode::Enter | KeyCode::Char('n' | 'N') | KeyCode::Esc => DialogEvent::Cancel,
            _ => DialogEvent::Pending,
        }
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let mut lines = text_lines(&self.lines, &self.theme);
        lines.push(Line::default());
        lines.push(Line::from(vec![
            button("Yes (y)", self.yes, &self.theme),
            Span::raw("  "),
            button("No (n)", !self.yes, &self.theme),
        ]));
        draw_box(frame, area, &self.title, lines, &self.theme);
    }
}

// ------------------------------------------------------------------ progress

/// The status lines of a [`ProgressDialog`], written by the job it watches.
#[derive(Debug, Clone, Default)]
pub struct ProgressLines(Arc<Mutex<Vec<String>>>);

impl ProgressLines {
    /// Replace what the dialog shows (redraw afterwards).
    pub fn set(&self, lines: Vec<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = lines;
    }

    /// What the dialog shows.
    pub fn get(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// A running job: its status, and Esc to cancel it. Whoever opened it closes
/// it when the job ends.
#[derive(Debug, Clone)]
pub struct ProgressDialog {
    title: String,
    lines: ProgressLines,
    theme: Theme,
}

impl ProgressDialog {
    /// A dialog titled `title` showing whatever is written to `lines`.
    pub fn new(title: impl Into<String>, lines: ProgressLines) -> Self {
        Self {
            title: title.into(),
            lines,
            theme: Theme::default(),
        }
    }
}

impl Dialog for ProgressDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        if key.code == KeyCode::Esc || (key.ctrl && key.code == KeyCode::Char('c')) {
            DialogEvent::Cancel
        } else {
            DialogEvent::Pending
        }
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let mut lines = text_lines(&self.lines.get(), &self.theme);
        lines.push(Line::default());
        lines.push(Line::from(button("Cancel (Esc)", true, &self.theme)));
        draw_box(frame, area, &self.title, lines, &self.theme);
    }
}

// ----------------------------------------------------------------- type name

/// The user must type `expected` exactly (k9s #319 / #2819). Used for
/// destructive actions: drain, deleting namespaces, nodes, CRDs, or several
/// objects at once.
#[derive(Debug, Clone)]
pub struct TypeNameDialog {
    title: String,
    lines: Vec<String>,
    expected: String,
    field: TextField,
    mismatch: bool,
    theme: Theme,
}

impl TypeNameDialog {
    /// A dialog that accepts only `expected`.
    pub fn new(title: impl Into<String>, lines: Vec<String>, expected: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            lines,
            expected: expected.into(),
            field: TextField::default(),
            mismatch: false,
            theme: Theme::default(),
        }
    }

    /// Use `theme`.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// What has been typed so far.
    pub fn typed(&self) -> &str {
        &self.field.text
    }
}

impl Dialog for TypeNameDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        match key.code {
            KeyCode::Esc => DialogEvent::Cancel,
            KeyCode::Enter => {
                if self.field.text == self.expected {
                    DialogEvent::Submit(DialogValue::Confirmed)
                } else {
                    self.mismatch = true;
                    DialogEvent::Pending
                }
            }
            _ => {
                if self.field.handle_key(key) {
                    self.mismatch = false;
                }
                DialogEvent::Pending
            }
        }
    }

    fn handle_paste(&mut self, text: &str) {
        self.field.paste(text);
        self.mismatch = false;
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let t = &self.theme;
        let mut lines = text_lines(&self.lines, t);
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("Type ", t.dialog_label),
            Span::styled(
                self.expected.clone(),
                t.dialog_label.add_modifier(Modifier::BOLD),
            ),
            Span::styled(" to confirm:", t.dialog_label),
        ]));
        let input_row = lines.len();
        let shown = format!("{:<w$}", self.field.text, w = self.expected.width().max(16));
        lines.push(Line::from(Span::styled(shown, t.dialog_field)));
        lines.push(Line::from(Span::styled(
            if self.mismatch {
                "does not match; Esc cancels"
            } else {
                "Enter confirms, Esc cancels"
            },
            if self.mismatch {
                t.flash_error
            } else {
                t.dialog_label
            },
        )));
        let inner = draw_box(frame, area, &self.title, lines, t);
        let col = u16::try_from(self.field.cursor_col()).unwrap_or(0);
        let row = u16::try_from(input_row).unwrap_or(0);
        frame.set_cursor_position(Position::new(inner.x + col, inner.y + row));
    }
}

// --------------------------------------------------------------------- input

/// The kind of one [`InputDialog`] field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldKind {
    /// Free text.
    Text,
    /// A decimal number.
    Number,
    /// A whole number, optionally with a lower bound.
    Integer {
        /// Smallest accepted value.
        min: Option<i64>,
    },
    /// A checkbox.
    Bool,
    /// One of a fixed set of options.
    Dropdown(Vec<String>),
}

/// One field of an [`InputDialog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSpec {
    /// Identifier returned with the value.
    pub name: String,
    /// Label shown left of the field.
    pub label: String,
    /// Kind (and validation).
    pub kind: FieldKind,
    /// Initial value (`"true"`/`"false"` for bools; an option for dropdowns).
    pub default: String,
    /// Text/number fields: an empty value is rejected.
    pub required: bool,
}

impl FieldSpec {
    /// A field with an empty default that is not required.
    pub fn new(name: impl Into<String>, label: impl Into<String>, kind: FieldKind) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            kind,
            default: String::new(),
            required: false,
        }
    }

    /// Set the initial value.
    pub fn default_value(mut self, v: impl Into<String>) -> Self {
        self.default = v.into();
        self
    }

    /// Reject an empty value.
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    fn validate(&self, value: &str) -> Result<(), String> {
        let v = value.trim();
        match &self.kind {
            FieldKind::Text | FieldKind::Number | FieldKind::Integer { .. }
                if v.is_empty() && self.required =>
            {
                Err(format!("{} is required", self.label))
            }
            FieldKind::Number if !v.is_empty() && v.parse::<f64>().is_err() => {
                Err(format!("{} must be a number", self.label))
            }
            FieldKind::Integer { min } if !v.is_empty() => match v.parse::<i64>() {
                Err(_) => Err(format!("{} must be a whole number", self.label)),
                Ok(n) if min.is_some_and(|m| n < m) => Err(format!(
                    "{} must be at least {}",
                    self.label,
                    min.unwrap_or_default()
                )),
                Ok(_) => Ok(()),
            },
            _ => Ok(()),
        }
    }
}

/// A small form with an OK and a Cancel button.
///
/// Keys: `Tab`/`Down` and `Shift-Tab`/`Up` move between fields and the buttons;
/// `Enter` advances, and submits on the last field or *OK*; `Space`/`Left`/`Right`
/// toggle a checkbox or cycle a dropdown; `Esc` cancels.
///
/// A [destructive](InputDialog::destructive) form is different: it starts on
/// *Cancel*, `Enter` on a field never submits (after the last field it returns
/// to *Cancel*), and confirming takes a move to the confirm button or `y`.
#[derive(Debug, Clone)]
pub struct InputDialog {
    title: String,
    lines: Vec<String>,
    specs: Vec<FieldSpec>,
    values: Vec<TextField>,
    focus: usize,
    error: Option<String>,
    /// Label of the confirm button of a destructive form.
    destructive: Option<String>,
    theme: Theme,
}

impl InputDialog {
    /// A form titled `title`.
    pub fn new(title: impl Into<String>, specs: Vec<FieldSpec>) -> Self {
        let values = specs.iter().map(|s| TextField::new(&s.default)).collect();
        let mut d = Self {
            title: title.into(),
            lines: Vec::new(),
            specs,
            values,
            focus: 0,
            error: None,
            destructive: None,
            theme: Theme::default(),
        };
        for i in 0..d.specs.len() {
            d.normalise(i);
        }
        d
    }

    /// Guard a destructive operation: the confirm button reads `confirm`,
    /// focus starts on *Cancel* so a stray `Enter` cancels, and `y`/`n` answer
    /// directly (except while a text field has focus).
    pub fn destructive(mut self, confirm: impl Into<String>) -> Self {
        self.destructive = Some(confirm.into());
        self.focus = self.ok_index() + 1;
        self
    }

    /// Informational lines above the fields.
    pub fn with_lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines;
        self
    }

    /// Use `theme`.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Current value of field `name`.
    pub fn value(&self, name: &str) -> Option<&str> {
        let i = self.specs.iter().position(|s| s.name == name)?;
        Some(&self.values[i].text)
    }

    /// Index of the focused control: a field, then OK, then Cancel.
    pub fn focus(&self) -> usize {
        self.focus
    }

    /// The validation error shown, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Make bool and dropdown values valid.
    fn normalise(&mut self, i: usize) {
        match &self.specs[i].kind {
            FieldKind::Bool => {
                let on = matches!(self.values[i].text.as_str(), "true" | "yes" | "y" | "1");
                self.values[i] = TextField::new(if on { "true" } else { "false" });
            }
            FieldKind::Dropdown(opts) => {
                if !opts.contains(&self.values[i].text)
                    && let Some(first) = opts.first()
                {
                    self.values[i] = TextField::new(first);
                }
            }
            _ => {}
        }
    }

    fn ok_index(&self) -> usize {
        self.specs.len()
    }

    fn cycle(&mut self, i: usize, delta: isize) {
        match &self.specs[i].kind {
            FieldKind::Bool => {
                let on = self.values[i].text == "true";
                self.values[i] = TextField::new(if on { "false" } else { "true" });
            }
            FieldKind::Dropdown(opts) if !opts.is_empty() => {
                let cur = opts
                    .iter()
                    .position(|o| *o == self.values[i].text)
                    .unwrap_or(0);
                let n = isize::try_from(opts.len()).unwrap_or(1);
                let next = (isize::try_from(cur).unwrap_or(0) + delta).rem_euclid(n);
                self.values[i] = TextField::new(&opts[usize::try_from(next).unwrap_or(0)]);
            }
            _ => {}
        }
    }

    fn on_text_field(&self) -> bool {
        self.specs.get(self.focus).is_some_and(|s| {
            matches!(
                s.kind,
                FieldKind::Text | FieldKind::Number | FieldKind::Integer { .. }
            )
        })
    }

    fn submit(&mut self) -> DialogEvent {
        for (spec, v) in self.specs.iter().zip(&self.values) {
            if let Err(e) = spec.validate(&v.text) {
                self.error = Some(e);
                self.focus = self
                    .specs
                    .iter()
                    .position(|s| s.name == spec.name)
                    .unwrap_or(0);
                return DialogEvent::Pending;
            }
        }
        DialogEvent::Submit(DialogValue::Fields(
            self.specs
                .iter()
                .zip(&self.values)
                .map(|(s, v)| (s.name.clone(), v.text.trim().to_owned()))
                .collect(),
        ))
    }

    fn move_focus(&mut self, delta: isize) {
        let n = isize::try_from(self.specs.len() + 2).unwrap_or(2);
        let next = (isize::try_from(self.focus).unwrap_or(0) + delta).rem_euclid(n);
        self.focus = usize::try_from(next).unwrap_or(0);
    }
}

impl Dialog for InputDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        let on_field = self.focus < self.specs.len();
        let guarded = self.destructive.is_some();
        match key.code {
            KeyCode::Esc => return DialogEvent::Cancel,
            KeyCode::Char('y' | 'Y')
                if guarded && !key.ctrl && !key.alt && !self.on_text_field() =>
            {
                return self.submit();
            }
            KeyCode::Char('n' | 'N')
                if guarded && !key.ctrl && !key.alt && !self.on_text_field() =>
            {
                return DialogEvent::Cancel;
            }
            KeyCode::Tab if key.shift => self.move_focus(-1),
            KeyCode::Tab | KeyCode::Down => self.move_focus(1),
            KeyCode::Up => self.move_focus(-1),
            KeyCode::Enter if guarded && on_field => {
                // Never submits: past the last field comes Cancel, not OK.
                let last = self.focus + 1 == self.specs.len();
                self.move_focus(if last { 2 } else { 1 });
            }
            KeyCode::Enter => {
                if self.focus == self.ok_index() || (!guarded && self.focus + 1 == self.ok_index())
                {
                    return self.submit();
                }
                if self.focus > self.ok_index() {
                    return DialogEvent::Cancel;
                }
                self.move_focus(1);
            }
            _ if !on_field => {
                if matches!(key.code, KeyCode::Left | KeyCode::Right) {
                    self.focus = if self.focus == self.ok_index() {
                        self.ok_index() + 1
                    } else {
                        self.ok_index()
                    };
                }
            }
            _ => {
                let i = self.focus;
                match (&self.specs[i].kind, key.code) {
                    (
                        FieldKind::Bool | FieldKind::Dropdown(_),
                        KeyCode::Char(' ') | KeyCode::Right,
                    ) => {
                        self.cycle(i, 1);
                    }
                    (FieldKind::Bool | FieldKind::Dropdown(_), KeyCode::Left) => self.cycle(i, -1),
                    (FieldKind::Bool | FieldKind::Dropdown(_), _) => {}
                    (kind, KeyCode::Char(c))
                        if !key.ctrl
                            && matches!(kind, FieldKind::Number | FieldKind::Integer { .. })
                            && !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e')) => {}
                    _ => {
                        self.values[i].handle_key(key);
                    }
                }
            }
        }
        self.error = None;
        DialogEvent::Pending
    }

    fn handle_paste(&mut self, text: &str) {
        let i = self.focus;
        if i < self.specs.len()
            && matches!(
                self.specs[i].kind,
                FieldKind::Text | FieldKind::Number | FieldKind::Integer { .. }
            )
        {
            self.values[i].paste(text);
            self.error = None;
        }
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let t = &self.theme;
        let label_w = self
            .specs
            .iter()
            .map(|s| s.label.width())
            .max()
            .unwrap_or(0);
        let mut lines = text_lines(&self.lines, t);
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let first_field = lines.len();
        for (i, (spec, v)) in self.specs.iter().zip(&self.values).enumerate() {
            let focused = i == self.focus;
            let shown = match &spec.kind {
                FieldKind::Bool => (if v.text == "true" { "[x]" } else { "[ ]" }).to_owned(),
                FieldKind::Dropdown(_) => format!("< {} >", v.text),
                _ => format!("{:<20}", v.text),
            };
            let style = if focused {
                t.dialog_field.add_modifier(Modifier::REVERSED)
            } else {
                t.dialog_field
            };
            let label = format!("{:>w$}: ", spec.label, w = label_w);
            lines.push(Line::from(vec![
                Span::styled(label, t.dialog_label),
                Span::styled(shown, style),
            ]));
        }
        lines.push(Line::default());
        let (ok, cancel) = match &self.destructive {
            Some(confirm) => (format!("{confirm} (y)"), "Cancel (n)"),
            None => ("OK".to_owned(), "Cancel"),
        };
        lines.push(Line::from(vec![
            button(&ok, self.focus == self.ok_index(), t),
            Span::raw("  "),
            button(cancel, self.focus == self.ok_index() + 1, t),
        ]));
        if let Some(e) = &self.error {
            lines.push(Line::from(Span::styled(e.clone(), t.flash_error)));
        }
        let inner = draw_box(frame, area, &self.title, lines, t);
        if self.focus < self.specs.len()
            && matches!(
                self.specs[self.focus].kind,
                FieldKind::Text | FieldKind::Number | FieldKind::Integer { .. }
            )
        {
            let col = label_w + 2 + self.values[self.focus].cursor_col();
            let x = inner.x + u16::try_from(col).unwrap_or(0);
            let y = inner.y + u16::try_from(first_field + self.focus).unwrap_or(0);
            frame.set_cursor_position(Position::new(x, y));
        }
    }
}

// -------------------------------------------------------------------- picker

/// Choose one item from a list.
#[derive(Debug, Clone)]
pub struct PickerDialog {
    title: String,
    lines: Vec<String>,
    items: Vec<String>,
    selected: usize,
    theme: Theme,
}

impl PickerDialog {
    /// A picker over `items` (must not be empty to be useful).
    pub fn new(title: impl Into<String>, items: Vec<String>) -> Self {
        Self {
            title: title.into(),
            lines: Vec::new(),
            items,
            selected: 0,
            theme: Theme::default(),
        }
    }

    /// Informational lines above the list.
    pub fn with_lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines;
        self
    }

    /// Start with item `i` selected.
    pub fn with_selected(mut self, i: usize) -> Self {
        self.selected = i.min(self.items.len().saturating_sub(1));
        self
    }

    /// Use `theme`.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// The highlighted item.
    pub fn selected(&self) -> usize {
        self.selected
    }
}

impl Dialog for PickerDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        let n = self.items.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return DialogEvent::Cancel,
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(n.saturating_sub(1));
            }
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = n.saturating_sub(1),
            KeyCode::Enter if n > 0 => {
                return DialogEvent::Submit(DialogValue::Picked(self.selected));
            }
            _ => {}
        }
        DialogEvent::Pending
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let t = &self.theme;
        let mut lines = text_lines(&self.lines, t);
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        for (i, item) in self.items.iter().enumerate() {
            let on = i == self.selected;
            let mark = if on { "> " } else { "  " };
            let style = if on {
                t.dialog_button_focus
            } else {
                t.dialog_label
            };
            lines.push(Line::from(Span::styled(format!("{mark}{item}"), style)));
        }
        draw_box(frame, area, &self.title, lines, t);
    }
}

// ------------------------------------------------------------------- columns

/// Choose which columns a table shows and in what order: `space` shows or
/// hides, `shift-j`/`shift-k` move, `r` goes back to the default.
#[derive(Debug, Clone)]
pub struct ColumnsDialog {
    columns: Vec<(String, bool)>,
    selected: usize,
    theme: Theme,
}

impl ColumnsDialog {
    /// A dialog over `(name, shown)` pairs in display order.
    pub fn new(columns: Vec<(String, bool)>) -> Self {
        Self {
            columns,
            selected: 0,
            theme: Theme::default(),
        }
    }

    fn layout(&self) -> ColumnLayout {
        let names = |on: bool| {
            let matching = self.columns.iter().filter(|(_, shown)| *shown == on);
            matching.map(|(name, _)| name.clone()).collect()
        };
        ColumnLayout {
            shown: names(true),
            hidden: names(false),
        }
    }

    /// Move the highlighted column one place up or down.
    fn shift(&mut self, down: bool) {
        let to = if down {
            (self.selected + 1).min(self.columns.len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
        if to != self.selected {
            self.columns.swap(self.selected, to);
            self.selected = to;
        }
    }
}

impl Dialog for ColumnsDialog {
    fn handle_key(&mut self, key: &Key) -> DialogEvent {
        let last = self.columns.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return DialogEvent::Cancel,
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
            KeyCode::Char('K') => self.shift(false),
            KeyCode::Char('J') => self.shift(true),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::Char(' ') => {
                if let Some((_, on)) = self.columns.get_mut(self.selected) {
                    *on = !*on;
                }
            }
            KeyCode::Char('r') => return DialogEvent::Submit(DialogValue::Columns(None)),
            KeyCode::Enter => {
                return DialogEvent::Submit(DialogValue::Columns(Some(self.layout())));
            }
            _ => {}
        }
        DialogEvent::Pending
    }

    fn set_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let t = &self.theme;
        // A window of rows around the cursor, leaving room for border and help.
        let rows = usize::from(area.height.saturating_sub(6)).max(1);
        let from = self.selected.saturating_sub(rows - 1);
        let mut lines: Vec<Line<'static>> = self
            .columns
            .iter()
            .enumerate()
            .skip(from)
            .take(rows)
            .map(|(i, (name, on))| {
                let style = if i == self.selected {
                    t.dialog_button_focus
                } else {
                    t.dialog_label
                };
                let mark = if *on { 'x' } else { ' ' };
                Line::from(Span::styled(format!("[{mark}] {name}"), style))
            })
            .collect();
        lines.push(Line::default());
        lines.extend(text_lines(
            &["space show  J/K move  r default".to_owned()],
            t,
        ));
        draw_box(frame, area, "Columns", lines, t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_testkit::{insta, render_to_string};

    fn k(c: KeyCode) -> Key {
        Key::new(c)
    }
    fn ch(c: char) -> Key {
        Key::new(KeyCode::Char(c))
    }
    fn type_str(d: &mut dyn Dialog, s: &str) {
        for c in s.chars() {
            d.handle_key(&ch(c));
        }
    }
    fn shot(d: &mut dyn Dialog) -> String {
        render_to_string(60, 14, |f| d.draw(f, f.area()))
    }

    fn confirm() -> ConfirmDialog {
        ConfirmDialog::new(
            "Delete",
            vec![
                "Delete pod default/web-1?".into(),
                "propagation: background".into(),
            ],
        )
    }

    #[test]
    fn columns_are_hidden_and_moved() {
        let mut d = ColumnsDialog::new(vec![
            ("NAME".into(), true),
            ("READY".into(), true),
            ("IP".into(), false),
        ]);
        d.handle_key(&ch('j'));
        d.handle_key(&ch(' '));
        d.handle_key(&ch('j'));
        d.handle_key(&ch(' '));
        d.handle_key(&ch('K'));
        d.handle_key(&ch('K'));
        let layout = ColumnLayout {
            shown: vec!["IP".into(), "NAME".into()],
            hidden: vec!["READY".into()],
        };
        assert_eq!(
            d.handle_key(&k(KeyCode::Enter)),
            DialogEvent::Submit(DialogValue::Columns(Some(layout)))
        );
        assert!(shot(&mut d).contains("[x] IP"));
        assert_eq!(
            d.handle_key(&ch('r')),
            DialogEvent::Submit(DialogValue::Columns(None))
        );
    }

    #[test]
    fn confirm_defaults_to_no() {
        let mut d = confirm();
        assert!(!d.yes_focused());
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Cancel);
        assert_eq!(
            d.handle_key(&ch('y')),
            DialogEvent::Submit(DialogValue::Confirmed)
        );
        assert_eq!(d.handle_key(&ch('n')), DialogEvent::Cancel);
        assert_eq!(d.handle_key(&k(KeyCode::Esc)), DialogEvent::Cancel);
        // Tab to Yes, then Enter confirms.
        assert_eq!(d.handle_key(&k(KeyCode::Tab)), DialogEvent::Pending);
        assert!(d.yes_focused());
        assert_eq!(
            d.handle_key(&k(KeyCode::Enter)),
            DialogEvent::Submit(DialogValue::Confirmed)
        );
        // Ctrl-y is not "yes".
        assert_eq!(d.handle_key(&Key::ctrl('y')), DialogEvent::Pending);
    }

    #[test]
    fn confirm_snapshot() {
        insta::assert_snapshot!(shot(&mut confirm()));
    }

    #[test]
    fn type_name_needs_exact_match() {
        let mut d = TypeNameDialog::new("Drain", vec!["Drain node n1".into()], "n1");
        type_str(&mut d, "n");
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Pending);
        assert!(shot(&mut d).contains("does not match"));
        type_str(&mut d, "1");
        assert_eq!(
            d.handle_key(&k(KeyCode::Enter)),
            DialogEvent::Submit(DialogValue::Confirmed)
        );
        // Case matters and Backspace edits.
        let mut d = TypeNameDialog::new("Drain", vec![], "Node");
        type_str(&mut d, "nodes");
        d.handle_key(&k(KeyCode::Backspace));
        assert_eq!(d.typed(), "node");
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Pending);
        assert_eq!(d.handle_key(&k(KeyCode::Esc)), DialogEvent::Cancel);
    }

    #[test]
    fn type_name_takes_paste_but_not_newlines() {
        let mut d = TypeNameDialog::new("Delete", vec![], "kube-system");
        d.handle_paste("kube-system\n");
        assert_eq!(d.typed(), "kube-system");
        assert_eq!(
            d.handle_key(&k(KeyCode::Enter)),
            DialogEvent::Submit(DialogValue::Confirmed)
        );
    }

    #[test]
    fn type_name_snapshot() {
        let mut d = TypeNameDialog::new(
            "Drain node",
            vec!["Evict every pod from node worker-1.".into()],
            "worker-1",
        );
        type_str(&mut d, "worker");
        insta::assert_snapshot!(shot(&mut d));
    }

    fn delete_form() -> InputDialog {
        InputDialog::new(
            "Delete",
            vec![
                FieldSpec::new(
                    "propagation",
                    "Propagation",
                    FieldKind::Dropdown(vec!["background".into(), "orphan".into()]),
                ),
                FieldSpec::new("force", "Force", FieldKind::Bool),
            ],
        )
        .destructive("Delete")
    }

    #[test]
    fn destructive_form_cancels_on_the_default_focus() {
        let mut d = delete_form();
        assert_eq!(d.focus(), 3, "Cancel");
        assert!(shot(&mut d).contains("Delete (y)"));
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Cancel);
        assert_eq!(delete_form().handle_key(&ch('n')), DialogEvent::Cancel);
    }

    #[test]
    fn destructive_form_never_submits_from_a_field() {
        let mut d = delete_form();
        d.handle_key(&k(KeyCode::Tab)); // wraps to the first field
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Pending);
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Pending);
        assert_eq!(d.focus(), 3, "back on Cancel, not on the confirm button");
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Cancel);
    }

    #[test]
    fn destructive_form_confirms_by_button_or_y_keeping_options() {
        let values = |force: &str| {
            DialogEvent::Submit(DialogValue::Fields(vec![
                ("propagation".into(), "background".into()),
                ("force".into(), force.into()),
            ]))
        };
        let mut d = delete_form();
        d.handle_key(&k(KeyCode::Left));
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), values("false"));
        let mut d = delete_form();
        d.handle_key(&k(KeyCode::Up)); // OK
        d.handle_key(&k(KeyCode::Up)); // force
        d.handle_key(&ch(' '));
        assert_eq!(d.handle_key(&ch('y')), values("true"));
        assert_eq!(
            delete_form().handle_key(&Key::ctrl('y')),
            DialogEvent::Pending
        );
    }

    fn scale_form() -> InputDialog {
        InputDialog::new(
            "Scale",
            vec![
                FieldSpec::new("replicas", "Replicas", FieldKind::Integer { min: Some(0) })
                    .default_value("2")
                    .required(),
                FieldSpec::new("wait", "Wait", FieldKind::Bool),
                FieldSpec::new(
                    "policy",
                    "Policy",
                    FieldKind::Dropdown(vec!["background".into(), "foreground".into()]),
                ),
            ],
        )
        .with_lines(vec!["deployment default/web".into()])
    }

    #[test]
    fn input_validates_and_submits_in_field_order() {
        let mut d = scale_form();
        assert_eq!(d.value("replicas"), Some("2"));
        assert_eq!(d.value("wait"), Some("false"));
        assert_eq!(d.value("policy"), Some("background"));
        // Edit replicas to 15, then walk to the end with Enter.
        d.handle_key(&k(KeyCode::Backspace));
        type_str(&mut d, "15");
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Pending);
        assert_eq!(d.focus(), 1);
        d.handle_key(&ch(' ')); // toggle bool
        d.handle_key(&k(KeyCode::Enter));
        d.handle_key(&k(KeyCode::Right)); // dropdown -> foreground
        let ev = d.handle_key(&k(KeyCode::Enter)); // last field: submit
        let DialogEvent::Submit(v) = ev else {
            panic!("{ev:?}")
        };
        assert_eq!(v.field("replicas"), Some("15"));
        assert_eq!(v.field("wait"), Some("true"));
        assert_eq!(v.field("policy"), Some("foreground"));
        assert_eq!(
            v,
            DialogValue::Fields(vec![
                ("replicas".into(), "15".into()),
                ("wait".into(), "true".into()),
                ("policy".into(), "foreground".into()),
            ])
        );
    }

    #[test]
    fn input_rejects_bad_numbers_and_empty_required() {
        let mut d = scale_form();
        d.handle_key(&Key::ctrl('u'));
        assert_eq!(d.handle_key(&k(KeyCode::Tab)), DialogEvent::Pending);
        d.handle_key(&k(KeyCode::Tab));
        d.handle_key(&k(KeyCode::Tab)); // on OK
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Pending);
        assert_eq!(d.error(), Some("Replicas is required"));
        assert_eq!(d.focus(), 0, "focus jumps to the bad field");
        // Letters are not even accepted in an integer field; "-3" violates min.
        type_str(&mut d, "x-3");
        assert_eq!(d.value("replicas"), Some("-3"));
        d.handle_key(&k(KeyCode::Tab));
        d.handle_key(&k(KeyCode::Tab));
        d.handle_key(&k(KeyCode::Tab));
        d.handle_key(&k(KeyCode::Enter));
        assert_eq!(d.error(), Some("Replicas must be at least 0"));
    }

    #[test]
    fn input_cancel_button_and_esc() {
        let mut d = scale_form();
        assert_eq!(d.handle_key(&k(KeyCode::Esc)), DialogEvent::Cancel);
        let mut d = scale_form();
        for _ in 0..4 {
            d.handle_key(&k(KeyCode::Tab));
        }
        assert_eq!(d.focus(), 4); // Cancel
        assert_eq!(d.handle_key(&k(KeyCode::Enter)), DialogEvent::Cancel);
    }

    #[test]
    fn input_paste_goes_to_the_focused_text_field_only() {
        let mut d = scale_form();
        d.handle_paste("7\n");
        assert_eq!(d.value("replicas"), Some("27"));
        d.handle_key(&k(KeyCode::Tab)); // bool field: paste ignored
        d.handle_paste("true");
        assert_eq!(d.value("wait"), Some("false"));
    }

    #[test]
    fn input_snapshot() {
        let mut d = scale_form();
        insta::assert_snapshot!(shot(&mut d));
    }

    #[test]
    fn picker_moves_and_picks() {
        let mut d = PickerDialog::new("Propagation", vec!["a".into(), "b".into(), "c".into()]);
        d.handle_key(&ch('j'));
        d.handle_key(&k(KeyCode::Down));
        d.handle_key(&k(KeyCode::Down)); // clamped
        assert_eq!(d.selected(), 2);
        d.handle_key(&ch('k'));
        assert_eq!(
            d.handle_key(&k(KeyCode::Enter)),
            DialogEvent::Submit(DialogValue::Picked(1))
        );
        assert_eq!(d.handle_key(&k(KeyCode::Esc)), DialogEvent::Cancel);
        let mut empty = PickerDialog::new("x", vec![]);
        assert_eq!(empty.handle_key(&k(KeyCode::Enter)), DialogEvent::Pending);
    }

    #[test]
    fn picker_snapshot() {
        let mut d = PickerDialog::new(
            "Field conflicts",
            vec!["force apply".into(), "re-edit".into(), "cancel".into()],
        )
        .with_lines(vec![".spec.replicas (managed by kubectl)".into()])
        .with_selected(1);
        insta::assert_snapshot!(shot(&mut d));
    }

    #[test]
    fn dialogs_fit_tiny_screens() {
        // Must not panic when the terminal is smaller than the dialog.
        for d in [&mut confirm() as &mut dyn Dialog, &mut scale_form()] {
            let _ = render_to_string(10, 3, |f| d.draw(f, f.area()));
        }
    }
}
