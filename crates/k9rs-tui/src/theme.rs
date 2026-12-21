//! Colours and styles. Skins (Phase 1) will map onto [`Theme`].

use k9rs_core::Health;
use ratatui::style::{Color, Modifier, Style};

/// Every style the UI uses, in one place.
#[derive(Debug, Clone)]
pub struct Theme {
    /// Table header cells.
    pub header: Style,
    /// The header cell of the sorted column.
    pub header_sorted: Style,
    /// Patched onto the selected row.
    pub selected: Style,
    /// Patched onto marked rows.
    pub marked: Style,
    /// Rows with [`Health::Ok`] or [`Health::Unknown`].
    pub row_ok: Style,
    /// Rows with [`Health::Warn`].
    pub row_warn: Style,
    /// Rows with [`Health::Error`].
    pub row_error: Style,
    /// Rows with [`Health::Completed`].
    pub row_completed: Style,
    /// Filter / search matches.
    pub match_: Style,
    /// The current search match in a detail view.
    pub match_current: Style,
    /// Prompt prefix and text.
    pub prompt: Style,
    /// Prompt completion ghost text.
    pub prompt_ghost: Style,
    /// Informational flash messages.
    pub flash_info: Style,
    /// Error flash messages.
    pub flash_error: Style,
    /// Header labels.
    pub label: Style,
    /// Header values.
    pub value: Style,
    /// Inactive crumbs.
    pub crumb: Style,
    /// The last (active) crumb.
    pub crumb_active: Style,
    /// Footer key names.
    pub key: Style,
    /// Footer key descriptions.
    pub key_desc: Style,
    /// Healthy connection badge.
    pub conn_ok: Style,
    /// Degraded connection badge (reconnecting / stale).
    pub conn_warn: Style,
    /// Failed connection badge.
    pub conn_error: Style,
}

impl Default for Theme {
    fn default() -> Self {
        let bold = Modifier::BOLD;
        Self {
            header: Style::new().fg(Color::Cyan).add_modifier(bold),
            header_sorted: Style::new().fg(Color::Yellow).add_modifier(bold),
            selected: Style::new().add_modifier(Modifier::REVERSED),
            marked: Style::new().fg(Color::Magenta),
            row_ok: Style::new(),
            row_warn: Style::new().fg(Color::Yellow),
            row_error: Style::new().fg(Color::Red),
            row_completed: Style::new().fg(Color::DarkGray),
            match_: Style::new().fg(Color::Black).bg(Color::Yellow),
            match_current: Style::new().fg(Color::Black).bg(Color::LightRed),
            prompt: Style::new().fg(Color::White).add_modifier(bold),
            prompt_ghost: Style::new().fg(Color::DarkGray),
            flash_info: Style::new().fg(Color::Green),
            flash_error: Style::new().fg(Color::Red).add_modifier(bold),
            label: Style::new().fg(Color::DarkGray),
            value: Style::new().add_modifier(bold),
            crumb: Style::new().fg(Color::Black).bg(Color::Gray),
            crumb_active: Style::new().fg(Color::Black).bg(Color::Yellow),
            key: Style::new().fg(Color::Blue).add_modifier(bold),
            key_desc: Style::new().fg(Color::Gray),
            conn_ok: Style::new().fg(Color::Green),
            conn_warn: Style::new().fg(Color::Yellow),
            conn_error: Style::new().fg(Color::Red).add_modifier(bold),
        }
    }
}

impl Theme {
    /// The row style for a [`Health`].
    pub fn health_style(&self, health: Health) -> Style {
        match health {
            Health::Ok | Health::Unknown => self.row_ok,
            Health::Warn => self.row_warn,
            Health::Error => self.row_error,
            Health::Completed => self.row_completed,
        }
    }
}
