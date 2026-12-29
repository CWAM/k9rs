//! [`Shell`]: the root component wiring header, crumbs, the view stack, the
//! prompt, the flash line and the footer together.

use std::collections::HashMap;
use std::sync::Arc;

use k9rs_core::{Action, Key, KeyCode};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use unicode_width::UnicodeWidthStr as _;

use crate::chrome::{
    ChromeOptions, Flash, FlashLevel, Header, draw_crumbs, draw_footer, frame_block, titled_block,
};
use crate::component::{Component, KeyHint, Selection};
use crate::input::MouseInput;
use crate::keymap::{Keymap, Lookup, ids};
use crate::layout::{self, PaneId, Split};
use crate::prompt::{Prompt, PromptMode};
use crate::theme::Theme;
use crate::view_stack::ViewStack;

/// How the flash line of a filter that does not parse starts.
const FILTER_ERROR: &str = "filter:";

/// The views of one pane.
#[derive(Default)]
struct Pane {
    stack: ViewStack,
    filter_active: bool,
}

/// The whole screen. The application pushes views with [`Shell::push`] and feeds
/// it actions; it returns `Command` actions (from the prompt) as follow-ups.
///
/// Tabs and split panes: each pane of the [`layout::Layout`] has its own view
/// stack. Keys go to the focused pane; data goes to all of them, and only the
/// panes of the active tab are drawn.
///
/// Key routing: an open prompt gets every key and every paste. Otherwise the
/// global bindings (`:`, `/`, Esc) are checked, then the top view gets the key.
/// Esc first clears an active filter on the top view, then pops the stack.
pub struct Shell {
    /// Header (set `header.info` directly).
    pub header: Header,
    layout: layout::Layout,
    panes: HashMap<PaneId, Pane>,
    /// Where the panes and tab labels were drawn, for mouse clicks.
    pane_areas: Vec<(PaneId, Rect)>,
    tab_areas: Vec<(usize, Rect)>,
    prompt: Prompt,
    flash: Flash,
    theme: Theme,
    keymap: Arc<Keymap>,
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
            layout: layout::Layout::default(),
            panes: HashMap::from([(0, Pane::default())]),
            pane_areas: Vec::new(),
            tab_areas: Vec::new(),
            prompt: Prompt::new(),
            flash: Flash::default(),
            theme,
            keymap,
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

    /// The tabs and panes.
    pub fn layout(&self) -> &layout::Layout {
        &self.layout
    }

    /// Change the tabs and panes. New panes are empty: push a view into each
    /// of the returned ids before the next draw. The views of closed panes are
    /// dropped.
    pub fn set_layout(&mut self, layout: layout::Layout) -> Vec<PaneId> {
        let new: Vec<PaneId> = layout
            .panes()
            .filter(|p| !self.panes.contains_key(p))
            .collect();
        for id in &new {
            self.panes.insert(*id, Pane::default());
        }
        self.panes.retain(|id, _| layout.contains(*id));
        self.layout = layout;
        self.pane_areas.clear();
        self.tab_areas.clear();
        new
    }

    fn focused(&self) -> Option<&Pane> {
        self.panes.get(&self.layout.focused())
    }

    fn stack(&self) -> Option<&ViewStack> {
        self.focused().map(|p| &p.stack)
    }

    fn pane_mut(&mut self) -> Option<&mut Pane> {
        self.panes.get_mut(&self.layout.focused())
    }

    fn send_focused(&mut self, action: &Action) -> Vec<Action> {
        self.pane_mut()
            .map_or_else(Vec::new, |p| p.stack.handle_action(action))
    }

    /// Data goes to every pane; hidden ones may not ask for a redraw.
    fn broadcast(&mut self, action: &Action) -> Vec<Action> {
        let visible = self.layout.visible();
        let mut out = Vec::new();
        for (id, pane) in &mut self.panes {
            let mut replies = pane.stack.handle_action(action);
            if !visible.contains(id) {
                replies.retain(|r| *r != Action::Render);
            }
            out.extend(replies);
        }
        out
    }

    /// Replace the text of the top view of `pane` in place, keeping its scroll
    /// position. `false` when it is not a text view.
    pub fn replace_top_text_in(&mut self, pane: PaneId, text: &str) -> bool {
        self.panes
            .get_mut(&pane)
            .is_some_and(|p| p.stack.replace_top_text(text))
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

    /// Drop every view of `pane`, keeping the header, prompt completions and
    /// flash line. Push a view before the next draw.
    pub fn reset_views_in(&mut self, pane: PaneId) {
        if pane == self.layout.focused() {
            self.extra_hints.clear();
        }
        if let Some(p) = self.panes.get_mut(&pane) {
            *p = Pane::default();
        }
    }

    /// Replace the theme of the chrome. Views keep the theme they were built with.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Push a view on top of the focused pane's stack (a fresh view clears the
    /// filter state).
    pub fn push(&mut self, view: Box<dyn Component>) {
        self.push_in(self.layout.focused(), view);
    }

    /// [`Self::push`] for any pane.
    pub fn push_in(&mut self, pane: PaneId, view: Box<dyn Component>) {
        self.flash.clear_prefix(FILTER_ERROR);
        if let Some(p) = self.panes.get_mut(&pane) {
            p.filter_active = false;
            p.stack.push(view);
        }
    }

    /// Pop the top view of the focused pane (never the last one).
    pub fn pop(&mut self) -> bool {
        self.pop_in(self.layout.focused())
    }

    /// [`Self::pop`] for any pane.
    pub fn pop_in(&mut self, pane: PaneId) -> bool {
        self.flash.clear_prefix(FILTER_ERROR);
        self.panes.get_mut(&pane).is_some_and(|p| {
            p.filter_active = false;
            p.stack.pop().is_some()
        })
    }

    /// Number of views on the focused pane's stack.
    pub fn depth(&self) -> usize {
        self.stack().map_or(0, ViewStack::len)
    }

    /// Filter the top view of `pane`, as the filter prompt would.
    pub fn set_filter_in(&mut self, pane: PaneId, text: &str) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(p) = self.panes.get_mut(&pane) {
            p.filter_active = !text.is_empty();
            out = p.stack.handle_action(&Action::SetFilter(text.to_owned()));
        }
        out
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
                    if let Some(p) = self.pane_mut() {
                        p.filter_active = true;
                    }
                    return vec![Action::Render];
                }
                ids::BACK
                    if key.code == KeyCode::Esc
                        && !self.stack().is_some_and(ViewStack::owns_escape) =>
                {
                    // A view may have been opened with a filter already set.
                    let filtered = self.selection().is_some_and(|s| !s.filter.is_empty());
                    // A view that keeps track of its filter knows best.
                    let active = self.focused().is_some_and(|p| {
                        p.stack
                            .filter_text()
                            .map_or(p.filter_active, |f| !f.is_empty())
                    });
                    if active || filtered {
                        self.flash.clear_prefix(FILTER_ERROR);
                        return self
                            .set_filter_in(self.layout.focused(), "")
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
        self.send_focused(&Action::Key(key))
    }

    /// Prompt output: `SetFilter` goes to the top view; the rest bubbles up.
    fn route_prompt_output(&mut self, out: Vec<Action>) -> Vec<Action> {
        let mut result = Vec::new();
        for a in out {
            match a {
                Action::SetFilter(ref text) => {
                    // The view repeats the error if the new text is still bad.
                    // Flash it right here: a queued `Action::Error` could land
                    // after a later, valid keystroke and stay on screen.
                    self.flash.clear_prefix(FILTER_ERROR);
                    for r in self.set_filter_in(self.layout.focused(), text) {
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
                self.broadcast(action)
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
                let mut out = self.broadcast(action);
                if self.flash.tick() {
                    out.push(Action::Render);
                }
                out
            }
            a if ViewStack::is_broadcast(a) => self.broadcast(action),
            // Prompt output is routed already; a stray one from elsewhere goes to the top view.
            _ => self.send_focused(action),
        }
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Block::new().style(self.theme.body), area);
        self.pane_areas.clear();
        self.tab_areas.clear();
        let split = self.layout.visible().len() > 1;
        if self.full_screen && !split {
            let [body, status] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
            self.pane_areas.push((self.layout.focused(), body));
            if let Some(p) = self.pane_mut() {
                p.stack.draw(frame, body);
            }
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
        // The tab bar is breadcrumb-like chrome: `crumbsless` hides it too.
        let tabs_height = u16::from(!self.options.crumbsless && self.layout.tabs().len() > 1);
        // Split panes have their own breadcrumbs.
        let crumbs_height = u16::from(!self.options.crumbsless && !split);
        let [header, tabs, crumbs, body, status, footer] = Layout::vertical([
            Constraint::Length(header_height),
            Constraint::Length(tabs_height),
            Constraint::Length(crumbs_height),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        if header_height > 0 {
            let view = self.stack().and_then(Component::conn_state);
            self.header.set_view_conn(view);
            self.header.draw(frame, header, &self.theme);
        }
        if tabs_height > 0 {
            self.draw_tabs(frame, tabs);
        }
        if crumbs_height > 0
            && let Some(stack) = self.stack()
        {
            draw_crumbs(frame, crumbs, &stack.titles(), &self.theme);
        }
        self.draw_panes(frame, body);
        if self.prompt.is_active() {
            self.prompt.draw(frame, status, &self.theme);
        } else {
            self.flash.draw(frame, status, &self.theme);
        }
        // View-specific action and plugin keys first: they are what the footer
        // drops last on narrow terminals.
        let mut hints = self.extra_hints.clone();
        let mut own = self.stack().map_or_else(Vec::new, ViewStack::hints);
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
        if let MouseInput::Click { col, row } = *event {
            let at = Position::new(col, row);
            if let Some((i, _)) = self.tab_areas.iter().find(|(_, a)| a.contains(at)) {
                let mut layout = self.layout.clone();
                if layout.apply(layout::LayoutOp::GoTab(i + 1)) {
                    self.set_layout(layout);
                }
                return vec![Action::Render];
            }
            // A click focuses the pane it lands in.
            if let Some((id, _)) = self.pane_areas.iter().find(|(_, a)| a.contains(at)) {
                self.layout.focus(*id);
            }
        }
        self.pane_mut()
            .map_or_else(Vec::new, |p| p.stack.handle_mouse(event))
    }

    fn column_choices(&self) -> Option<Vec<(String, bool)>> {
        self.stack().and_then(ViewStack::column_choices)
    }

    fn set_column_layout(&mut self, layout: Option<k9rs_config::state::ColumnLayout>) {
        if let Some(p) = self.pane_mut() {
            p.stack.set_column_layout(layout);
        }
    }

    fn resort(&mut self, view: &k9rs_core::Gvr, column: &str, descending: bool) {
        for p in self.panes.values_mut() {
            p.stack.resort(view, column, descending);
        }
    }

    fn set_keymap(&mut self, table: &std::sync::Arc<crate::Keymap>) {
        for p in self.panes.values_mut() {
            p.stack.set_keymap(table);
        }
    }

    fn set_mouse(&mut self, on: bool) {
        for p in self.panes.values_mut() {
            p.stack.set_mouse(on);
        }
    }

    fn title(&self) -> String {
        self.stack().map_or_else(String::new, ViewStack::title)
    }

    fn export_csv(&self) -> Option<String> {
        self.stack().and_then(ViewStack::export_csv)
    }

    fn selection(&self) -> Option<Selection> {
        self.stack().and_then(ViewStack::selection)
    }
}

impl Shell {
    /// `1 pods  2 deployments(web)`, the active one highlighted.
    fn draw_tabs(&mut self, frame: &mut Frame, area: Rect) {
        let mut spans = Vec::new();
        let mut x = area.x;
        for (i, tab) in self.layout.tabs().iter().enumerate() {
            let title = self
                .panes
                .get(&tab.focused())
                .map_or_else(String::new, |p| p.stack.title());
            let text = format!(" {} {title} ", i + 1);
            let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
            let style = if i == self.layout.active() {
                self.theme.crumb_active
            } else {
                self.theme.crumb
            };
            let shown = Rect::new(x, area.y, width, 1).intersection(area);
            self.tab_areas.push((i, shown));
            x = x.saturating_add(width).saturating_add(1);
            spans.push(Span::styled(text, style));
            spans.push(Span::raw(" "));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    /// The panes of the active tab, each in its frame.
    fn draw_panes(&mut self, frame: &mut Frame, body: Rect) {
        let tab = self.layout.tab();
        let (ids, focused) = (tab.panes().to_vec(), tab.focused());
        let shares = vec![Constraint::Fill(1); ids.len()];
        let areas = match tab.split() {
            Split::SideBySide => Layout::horizontal(shares),
            Split::Stacked => Layout::vertical(shares),
        }
        .split(body);
        let split = ids.len() > 1;
        for (id, mut area) in ids.into_iter().zip(areas.iter().copied()) {
            self.pane_areas.push((id, area));
            let Some(pane) = self.panes.get_mut(&id) else {
                continue;
            };
            if split && !self.options.crumbsless {
                let [crumbs, rest] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
                draw_crumbs(frame, crumbs, &pane.stack.titles(), &self.theme);
                area = rest;
            }
            // Or a result taken while drawing leaves the title a frame behind.
            pane.stack.refresh();
            let mut block = match pane.stack.frame_title(&self.theme) {
                Some(title) => titled_block(title, &self.theme),
                None => frame_block(&pane.stack.title(), &self.theme),
            };
            if split && id == focused {
                block = block
                    .border_style(self.theme.border_focus)
                    .border_type(BorderType::Thick);
            }
            let inner = block.inner(area);
            frame.render_widget(block, area);
            pane.stack.draw(frame, inner);
        }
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
    use crate::layout::{LayoutOp, Split};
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
                labels: k9rs_core::Labels::default(),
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
        let actions = s.handle_paste("ddjj:q\n");
        assert!(actions.is_empty(), "{actions:?}");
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
        // The crumbs show the whole trail.
        assert!(screen(&mut s).contains(" pods   yaml"));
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
    fn a_flashed_error_expires_after_its_ticks() {
        let mut s = shell();
        s.handle_action(&Action::Error("boom".into()));
        let shown =
            |s: &mut Shell| render_to_string(80, 12, |f| s.draw(f, f.area())).contains("boom");
        for _ in 1..Flash::ERROR_TICKS {
            s.handle_action(&Action::Tick);
        }
        assert!(shown(&mut s));
        s.handle_action(&Action::Tick);
        assert!(!shown(&mut s));
    }

    #[test]
    fn full_screen_snapshot() {
        let mut s = shell();
        s.handle_action(&Action::ConnState(k9rs_core::ConnState::Live));
        s.handle_action(&Action::Status("hello".into()));
        k9rs_testkit::insta::assert_snapshot!(render_to_string(72, 12, |f| s.draw(f, f.area())));
    }

    #[test]
    fn the_header_shows_the_watch_of_the_view_in_focus() {
        use k9rs_core::ConnState;
        let mut s = shell();
        s.handle_action(&Action::ConnState(ConnState::Live));
        s.handle_action(&Action::ViewConn(
            gvr(),
            ConnState::Reconnecting { attempt: 1 },
        ));
        assert!(screen(&mut s).contains("reconnecting"));
        // A view over it with its own, healthy watch.
        let services = Gvr::core("v1", "services");
        s.push(Box::new(TableView::new(
            services.clone(),
            Arc::new(Keymap::k9s()),
        )));
        s.handle_action(&Action::ViewConn(services, ConnState::Live));
        let shown = screen(&mut s);
        assert!(shown.contains("● live") && !shown.contains("reconnecting"));
        // The session's own state still wins over a view's.
        s.handle_action(&Action::ConnState(ConnState::Connecting));
        assert!(screen(&mut s).contains("connecting…"));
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
        // The view's title: once in the crumbs, once in the frame's top edge.
        assert_eq!(full.matches("pods(kube-system)").count(), 2, "{full}");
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

    fn screen(s: &mut Shell) -> String {
        render_to_string(100, 12, |f| s.draw(f, f.area()))
    }

    /// Apply `op` and give new panes a text view called `title`.
    fn layout(s: &mut Shell, op: LayoutOp, title: &str) {
        let mut l = s.layout().clone();
        assert!(l.apply(op), "{op:?}");
        for id in s.set_layout(l) {
            let view = DetailView::new(title, "text", Arc::new(Keymap::detail()));
            s.push_in(id, Box::new(view));
        }
    }

    #[test]
    fn the_tab_bar_appears_with_a_second_tab_and_goes_with_crumbsless() {
        let mut s = shell();
        assert!(!screen(&mut s).contains(" 1 pods"));
        layout(&mut s, LayoutOp::NewTab, "second");
        let out = screen(&mut s);
        assert!(
            out.contains(" 1 pods  ") && out.contains(" 2 second"),
            "{out}"
        );
        assert!(!out.contains("web"), "the other tab is not drawn: {out}");
        s.toggle_crumbs();
        assert!(!screen(&mut s).contains(" 2 second"));
    }

    #[test]
    fn split_panes_are_both_drawn_and_keys_follow_the_focus() {
        let mut s = shell();
        layout(&mut s, LayoutOp::Split(Split::SideBySide), "second");
        let out = screen(&mut s);
        assert!(out.contains("web") && out.contains("second"), "{out}");
        assert_eq!(s.title(), "second");
        // The filter goes to the focused pane only.
        s.handle_action(&key('/'));
        s.handle_action(&key('x'));
        s.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        assert!(screen(&mut s).contains("web"));
        assert!(s.title().contains("/x"), "{}", s.title());
        // A click in the left pane focuses it.
        s.handle_mouse(&MouseInput::Click { col: 5, row: 6 });
        assert_eq!(s.title(), "pods");
        s.handle_mouse(&MouseInput::Click { col: 80, row: 6 });
        assert!(s.title().starts_with("second"));
    }

    #[test]
    fn data_reaches_background_tabs_without_asking_for_a_redraw() {
        let mut s = shell();
        layout(&mut s, LayoutOp::NewTab, "second");
        let delta = Action::TableDelta(gvr(), Delta::reset(Vec::new()));
        let actions = s.handle_action(&delta);
        assert!(actions.is_empty(), "{actions:?}");
        layout(&mut s, LayoutOp::PrevTab, "");
        assert!(!screen(&mut s).contains("web"), "the delta was applied");
    }
}
