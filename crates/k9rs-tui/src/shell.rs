//! [`Shell`]: the root component wiring header, crumbs, the view stack, the
//! prompt, the flash line and the footer together.

use std::sync::Arc;

use k9rs_core::{Action, Key, KeyCode};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::Block;

use crate::chrome::{
    ChromeOptions, Flash, FlashLevel, Header, draw_crumbs, draw_footer, frame_block, titled_block,
};
use crate::component::{Component, KeyHint, Selection};
use crate::input::MouseInput;
use crate::keymap::{Keymap, Lookup, ids};
use crate::prompt::{Prompt, PromptMode};
use crate::theme::Theme;
use crate::view_stack::ViewStack;

/// How the flash line of a filter that does not parse starts.
const FILTER_ERROR: &str = "filter:";

/// The whole screen. The application pushes views with [`Shell::push`] and feeds
/// it actions; it returns `Command` actions (from the prompt) as follow-ups.
///
/// Key routing: an open prompt gets every key and every paste. Otherwise the
/// global bindings (`:`, `/`, Esc) are checked, then the top view gets the key.
/// Esc first clears an active filter on the top view, then pops the stack.
pub struct Shell {
    /// Header (set `header.info` directly).
    pub header: Header,
    stack: ViewStack,
    prompt: Prompt,
    flash: Flash,
    theme: Theme,
    keymap: Arc<Keymap>,
    filter_active: bool,
    options: ChromeOptions,
    full_screen: bool,
    extra_hints: Vec<KeyHint>,
    relabel: Option<Relabel>,
}

/// Rewrites the key of a built-in footer hint (user key bindings); `None`
/// drops the hint.
pub type Relabel = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

impl Shell {
    /// A shell with no views yet; push at least one before drawing.
    pub fn new(keymap: Arc<Keymap>, theme: Theme) -> Self {
        Self {
            header: Header::new(),
            stack: ViewStack::new(),
            prompt: Prompt::new(),
            flash: Flash::default(),
            theme,
            keymap,
            filter_active: false,
            options: ChromeOptions::default(),
            full_screen: false,
            extra_hints: Vec::new(),
            relabel: None,
        }
    }

    /// Apply `--headless` / `--logoless`.
    #[must_use]
    pub fn with_options(mut self, options: ChromeOptions) -> Self {
        self.header.logo = !options.logoless;
        self.options = options;
        self
    }

    /// Change the chrome switches of a running shell.
    pub fn set_options(&mut self, options: ChromeOptions) {
        self.header.logo = !options.logoless;
        self.options = options;
    }

    /// Give the top view the whole screen but the status line
    /// (`ui.defaultsToFullScreen`).
    pub fn set_full_screen(&mut self, on: bool) {
        self.full_screen = on;
    }

    /// Replace the text of the top view in place, keeping its scroll position.
    /// `false` when it is not a text view.
    pub fn replace_top_text(&mut self, text: &str) -> bool {
        self.stack.replace_top_text(text)
    }

    /// Footer hints appended after the top view's own (action keys, plugin keys).
    pub fn set_extra_hints(&mut self, hints: Vec<KeyHint>) {
        self.extra_hints = hints;
    }

    /// Show the views' and the shell's own hints through `relabel`.
    pub fn set_relabel(&mut self, relabel: Relabel) {
        self.relabel = Some(relabel);
    }

    /// Show or hide the header (k9s `ctrl-e`).
    pub fn toggle_header(&mut self) {
        self.options.headless = !self.options.headless;
    }

    /// Show or hide the breadcrumbs (k9s `ctrl-g`).
    pub fn toggle_crumbs(&mut self) {
        self.options.crumbsless = !self.options.crumbsless;
    }

    /// Open the `:` prompt with `text` already typed.
    pub fn open_command(&mut self, text: &str) {
        self.prompt.open(PromptMode::Command, text);
    }

    /// Drop every view, keeping the header, prompt completions and flash line.
    /// Push a view before the next draw.
    pub fn reset_views(&mut self) {
        self.filter_active = false;
        self.extra_hints.clear();
        self.stack = ViewStack::new();
    }

    /// Replace the theme of the chrome. Views keep the theme they were built with.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Push a view on top of the stack (a fresh view clears the filter state).
    pub fn push(&mut self, view: Box<dyn Component>) {
        self.filter_active = false;
        self.flash.clear_prefix(FILTER_ERROR);
        self.stack.push(view);
    }

    /// Pop the top view (never the last one).
    pub fn pop(&mut self) -> bool {
        self.filter_active = false;
        self.flash.clear_prefix(FILTER_ERROR);
        self.stack.pop().is_some()
    }

    /// Number of views on the stack.
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    /// Mutable access to the prompt (to inject completions).
    pub fn prompt_mut(&mut self) -> &mut Prompt {
        &mut self.prompt
    }

    /// The prompt, read-only.
    pub fn prompt(&self) -> &Prompt {
        &self.prompt
    }

    /// The current flash message.
    pub fn flash(&self) -> &Flash {
        &self.flash
    }

    fn on_key(&mut self, key: Key) -> Vec<Action> {
        if self.prompt.is_active() {
            let out = self.prompt.handle_key(&key);
            return self.route_prompt_output(out);
        }
        // Stateless single-key global bindings.
        if let Lookup::Action(id) = self.keymap.lookup(&[key]) {
            match id.as_str() {
                ids::COMMAND => {
                    self.prompt.open(PromptMode::Command, "");
                    return vec![Action::Render];
                }
                ids::FILTER => {
                    self.prompt.open(PromptMode::Filter, "");
                    self.filter_active = true;
                    return vec![Action::Render];
                }
                ids::BACK if key.code == KeyCode::Esc && !self.stack.owns_escape() => {
                    // A view may have been opened with a filter already set.
                    let filtered = self.stack.selection().is_some_and(|s| !s.filter.is_empty());
                    // A view that keeps track of its filter knows best.
                    let active = self
                        .stack
                        .filter_text()
                        .map_or(self.filter_active, |f| !f.is_empty());
                    if active || filtered {
                        self.filter_active = false;
                        self.flash.clear_prefix(FILTER_ERROR);
                        return self
                            .stack
                            .handle_action(&Action::SetFilter(String::new()))
                            .into_iter()
                            .chain([Action::Render])
                            .collect();
                    }
                    self.pop();
                    return vec![Action::Render];
                }
                _ => {}
            }
        }
        self.stack.handle_action(&Action::Key(key))
    }

    /// Prompt output: `SetFilter` goes to the top view; the rest bubbles up.
    fn route_prompt_output(&mut self, out: Vec<Action>) -> Vec<Action> {
        let mut result = Vec::new();
        for a in out {
            match a {
                Action::SetFilter(ref text) => {
                    self.filter_active = !text.is_empty();
                    // The view repeats the error if the new text is still bad.
                    // Flash it right here: a queued `Action::Error` could land
                    // after a later, valid keystroke and stay on screen.
                    self.flash.clear_prefix(FILTER_ERROR);
                    for r in self.stack.handle_action(&a) {
                        match r {
                            Action::Error(e) => self.flash.set(FlashLevel::Error, e),
                            other => result.push(other),
                        }
                    }
                }
                other => result.push(other),
            }
        }
        result
    }
}

impl Component for Shell {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::Key(k) => self.on_key(*k),
            Action::ConnState(c) => {
                self.header.set_conn(c.clone());
                self.stack.handle_action(action)
            }
            Action::Status(s) => {
                self.flash.set(FlashLevel::Info, s.clone());
                vec![Action::Render]
            }
            Action::Error(e) => {
                self.flash.set(FlashLevel::Error, e.clone());
                vec![Action::Render]
            }
            Action::Tick => {
                let mut out = self.stack.handle_action(action);
                if self.flash.tick() {
                    out.push(Action::Render);
                }
                out
            }
            // Prompt output is routed already; a stray one from elsewhere goes to the top view.
            _ => self.stack.handle_action(action),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Block::new().style(self.theme.body), area);
        if self.full_screen {
            let [body, status] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
            self.stack.draw(frame, body);
            if self.prompt.is_active() {
                self.prompt.draw(frame, status, &self.theme);
            } else {
                self.flash.draw(frame, status, &self.theme);
            }
            return;
        }
        let header_height = if self.options.headless {
            0
        } else {
            self.header.height()
        };
        let crumbs_height = u16::from(!self.options.crumbsless);
        let [header, crumbs, body, status, footer] = Layout::vertical([
            Constraint::Length(header_height),
            Constraint::Length(crumbs_height),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        if header_height > 0 {
            self.header.draw(frame, header, &self.theme);
        }
        if crumbs_height > 0 {
            draw_crumbs(frame, crumbs, &self.stack.titles(), &self.theme);
        }
        let block = match self.stack.frame_title(&self.theme) {
            Some(title) => titled_block(title, &self.theme),
            None => frame_block(&self.stack.title(), &self.theme),
        };
        let inner = block.inner(body);
        frame.render_widget(block, body);
        self.stack.draw(frame, inner);
        if self.prompt.is_active() {
            self.prompt.draw(frame, status, &self.theme);
        } else {
            self.flash.draw(frame, status, &self.theme);
        }
        // View-specific action and plugin keys first: they are what the footer
        // drops last on narrow terminals.
        let mut hints = self.extra_hints.clone();
        let mut own = self.stack.hints();
        own.extend([
            KeyHint::new(first_key(&self.keymap, ids::COMMAND), "cmd"),
            KeyHint::new(first_key(&self.keymap, ids::FILTER), "filter"),
            KeyHint::new(first_key(&self.keymap, ids::BACK), "back"),
        ]);
        if let Some(relabel) = &self.relabel {
            own.retain_mut(|h| match relabel(&h.key) {
                Some(key) => {
                    *h = KeyHint {
                        denied: h.denied,
                        ..KeyHint::new(key, std::mem::take(&mut h.desc))
                    };
                    true
                }
                None => false,
            });
        }
        hints.extend(own);
        draw_footer(frame, footer, &hints, &self.theme);
    }

    fn handle_paste(&mut self, text: &str) -> Vec<Action> {
        // Only a focused prompt takes pasted text; everything else drops it.
        let out = self.prompt.handle_paste(text);
        self.route_prompt_output(out)
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        if self.prompt.is_active() {
            return Vec::new();
        }
        self.stack.handle_mouse(event)
    }

    fn column_choices(&self) -> Option<Vec<(String, bool)>> {
        self.stack.column_choices()
    }

    fn set_column_layout(&mut self, layout: Option<k9rs_config::state::ColumnLayout>) {
        self.stack.set_column_layout(layout);
    }

    fn resort(&mut self, view: &k9rs_core::Gvr, column: &str, descending: bool) {
        self.stack.resort(view, column, descending);
    }

    fn set_keymap(&mut self, table: &std::sync::Arc<crate::Keymap>) {
        self.stack.set_keymap(table);
    }

    fn set_mouse(&mut self, on: bool) {
        self.stack.set_mouse(on);
    }

    fn title(&self) -> String {
        self.stack.title()
    }

    fn export_csv(&self) -> Option<String> {
        self.stack.export_csv()
    }

    fn selection(&self) -> Option<Selection> {
        self.stack.selection()
    }
}

fn first_key(map: &Keymap, id: &str) -> String {
    map.keys_for(id)
        .first()
        .map_or_else(String::new, ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detail::DetailView;
    use crate::table_view::TableView;
    use k9rs_core::{CellValue, ColumnSpec, Delta, Gvr, Health, ObjectKey, Row};
    use k9rs_testkit::render_to_string;

    fn gvr() -> Gvr {
        Gvr::core("v1", "pods")
    }

    fn shell() -> Shell {
        let km = Arc::new(Keymap::k9s());
        let mut s = Shell::new(km.clone(), Theme::default());
        s.header = Header::new().with_tz(jiff::tz::TimeZone::UTC);
        s.header.info.context = "kind-dev".into();
        s.header.info.namespace = "default".into();
        s.push(Box::new(TableView::new(gvr(), km)));
        s.handle_action(&Action::SetColumns(
            gvr(),
            vec![ColumnSpec::text("NAME"), ColumnSpec::text("STATUS")],
        ));
        let rows = ["web", "api", "db"]
            .iter()
            .map(|n| Row {
                key: ObjectKey::new(gvr(), Some("default".into()), *n),
                cells: vec![
                    CellValue::Text((*n).into()),
                    CellValue::Text("Running".into()),
                ],
                health: Health::Ok,
                labels: std::collections::BTreeMap::default(),
            })
            .collect::<Vec<_>>();
        s.handle_action(&Action::TableDelta(gvr(), Delta::reset(rows)));
        s
    }

    fn key(c: char) -> Action {
        Action::Key(Key::new(KeyCode::Char(c)))
    }

    #[test]
    fn colon_opens_prompt_and_enter_emits_command() {
        let mut s = shell();
        s.handle_action(&key(':'));
        assert!(s.prompt().is_active());
        for c in "svc".chars() {
            s.handle_action(&key(c));
        }
        let out = s.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        assert!(out.contains(&Action::Command("svc".into())));
        assert!(!s.prompt().is_active());
    }

    #[test]
    fn typing_in_prompt_never_triggers_action_keys() {
        let mut s = shell();
        s.handle_action(&key(':'));
        // 'j' / 'G' / 'w' would be navigation / toggles outside the prompt.
        for c in "jGw".chars() {
            s.handle_action(&key(c));
        }
        assert_eq!(s.prompt().text(), "jGw");
    }

    #[test]
    fn paste_only_reaches_prompt() {
        let mut s = shell();
        // No prompt: dropped (would otherwise be `d`elete, `j`, ... key presses).
        assert!(s.handle_paste("ddjj:q\n").is_empty());
        assert_eq!(s.depth(), 1);
        s.handle_action(&key('/'));
        let out = s.handle_paste("web");
        assert_eq!(s.prompt().text(), "web");
        // SetFilter was routed to the table, which asked for a redraw.
        assert!(out.contains(&Action::Render));
    }

    #[test]
    fn filter_prompt_filters_live_and_esc_clears_then_pops() {
        let mut s = shell();
        s.handle_action(&key('/'));
        s.handle_action(&key('w'));
        assert_eq!(s.title(), "pods /w");
        s.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        assert_eq!(s.title(), "pods /w"); // filter kept after Enter
        s.handle_action(&Action::Key(Key::new(KeyCode::Esc)));
        assert_eq!(s.title(), "pods"); // first Esc clears the filter
        s.push(Box::new(DetailView::new(
            "yaml",
            "a\nb",
            Arc::new(Keymap::detail()),
        )));
        assert_eq!(s.depth(), 2);
        s.handle_action(&Action::Key(Key::new(KeyCode::Esc)));
        assert_eq!(s.depth(), 1); // second Esc pops
        s.handle_action(&Action::Key(Key::new(KeyCode::Esc)));
        assert_eq!(s.depth(), 1);
    }

    #[test]
    fn filter_error_is_cleared_once_the_filter_parses() {
        let mut s = shell();
        s.handle_action(&key('/'));
        for c in "-l".chars() {
            s.handle_action(&key(c));
        }
        assert!(
            s.flash()
                .message()
                .is_some_and(|(_, m)| m.starts_with("filter:"))
        );
        for c in " app=web".chars() {
            s.handle_action(&key(c));
        }
        assert_eq!(s.flash().message(), None);
    }

    #[test]
    fn flash_status_and_error_expire() {
        let mut s = shell();
        s.handle_action(&Action::Error("boom".into()));
        assert!(render_to_string(80, 12, |f| s.draw(f, f.area())).contains("boom"));
        for _ in 0..Flash::ERROR_TICKS {
            s.handle_action(&Action::Tick);
        }
        assert!(!render_to_string(80, 12, |f| s.draw(f, f.area())).contains("boom"));
    }

    #[test]
    fn full_screen_snapshot() {
        let mut s = shell();
        s.handle_action(&Action::ConnState(k9rs_core::ConnState::Live));
        s.handle_action(&Action::Status("hello".into()));
        k9rs_testkit::insta::assert_snapshot!(render_to_string(72, 12, |f| s.draw(f, f.area())));
    }

    fn wide_shell(opts: ChromeOptions) -> Shell {
        let km = Arc::new(Keymap::k9s());
        let mut s = Shell::new(km.clone(), Theme::default()).with_options(opts);
        s.header = Header::new().with_tz(jiff::tz::TimeZone::UTC);
        s.header.logo = !opts.logoless;
        s.header.info.context = "kind-dev".into();
        s.push(Box::new(
            TableView::new(gvr(), km).with_title("pods(kube-system)"),
        ));
        s
    }

    #[test]
    fn logo_headless_and_logoless() {
        let screen = |o| {
            let mut s = wide_shell(o);
            render_to_string(100, 8, |f| s.draw(f, f.area()))
        };
        let full = screen(ChromeOptions::default());
        assert!(full.contains(crate::chrome::LOGO[0]), "{full}");
        assert!(full.contains("Context: kind-dev"));
        let logoless = screen(ChromeOptions {
            logoless: true,
            ..ChromeOptions::default()
        });
        assert!(!logoless.contains(crate::chrome::LOGO[0]));
        assert!(logoless.contains("Context: kind-dev"));
        let headless = screen(ChromeOptions {
            headless: true,
            ..ChromeOptions::default()
        });
        assert!(!headless.contains("Context:"));
        assert!(headless.contains("pods(kube-system)"));
    }

    #[test]
    fn frame_and_crumbs_show_the_controller_title() {
        let mut s = wide_shell(ChromeOptions::default());
        let out = render_to_string(100, 8, |f| s.draw(f, f.area()));
        // Once in the crumbs, once in the frame's top edge.
        assert_eq!(out.matches("pods(kube-system)").count(), 2, "{out}");
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn themed_borders_use_theme_styles() {
        let theme = Theme {
            border: ratatui::style::Style::new().fg(ratatui::style::Color::Red),
            title: ratatui::style::Style::new().fg(ratatui::style::Color::Green),
            ..Theme::default()
        };
        let km = Arc::new(Keymap::k9s());
        let mut s = Shell::new(km.clone(), theme);
        s.push(Box::new(TableView::new(gvr(), km)));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 10)).unwrap();
        term.draw(|f| s.draw(f, f.area())).unwrap();
        let buf = term.backend().buffer();
        // Frame starts below the header (2) and crumbs (1): row 3.
        assert_eq!(buf[(0, 3)].fg, ratatui::style::Color::Red);
        assert_eq!(buf[(3, 3)].fg, ratatui::style::Color::Green);
    }
}
