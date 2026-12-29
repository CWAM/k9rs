//! [`Root`]: the TUI root component. Wraps the tui [`Shell`], applies
//! controller UI commands, shows modal dialogs and turns row-level keys into
//! controller messages.
//!
//! The table emits [`Action::Select`] on Enter and passes every key it does not
//! bind up as [`Action::Key`]. `y`/`d`/`l`/`p`/`x` become [`CtlMsg::Select`]
//! with an intent for the selected row; `c` copies the selected name (it needs
//! the clipboard, not the cluster; on nodes `c` is *cordon* instead); everything
//! else (delete, scale, plugins, ...) becomes [`CtlMsg::Key`] carrying the
//! table's [`Selection`], so the controller can look it up in the action table.
//! Keys of `override: true` plugins ([`UiCmd::Overrides`]) skip the built-in
//! meaning and go to the controller too.
//!
//! `c` mirrors k9s: it copies everywhere except on the nodes table, where it is
//! *cordon*. In `--readonly` mode k9s does not bind cordon, so there `c` copies
//! on nodes as well.
//!
//! While a dialog is open it owns every key and paste. While an action is being
//! prepared ([`UiCmd::Busy`]) keys are dropped; Esc cancels the action.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use k9rs_config::{Env, paths};
use k9rs_core::fs::write_new_private;
use k9rs_core::{Action, Gvr, Key, KeyCode, MouseAction, escape_untrusted};
use k9rs_tui::DetailFeed;
use k9rs_tui::chrome::ChromeOptions;
use k9rs_tui::input::MouseInput;
use k9rs_tui::keymap::normalize;
use k9rs_tui::layout::Layout;
use k9rs_tui::syntax::{Language, SyntaxHighlighter};
use k9rs_tui::{
    ColumnsDialog, Component, DetailView, Dialog, DialogEvent, DialogValue, KeyHint, Keymap,
    LayoutOp, PaneId, PromptMode, Selection, Shell, Split, TableView, Theme,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Span;
use ratatui::widgets::{Clear, Paragraph};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::actions::{self, Override};
use crate::clipboard::{Clipboard, Method};
use crate::diff_view::Gutter;
use crate::hotkeys::{self, Hotkeys};
use crate::keys::{Keys, Press, Scope};
use crate::logs::{SharedLogView, Window};
use crate::msg::{CtlMsg, Intent, UiCmd, ViewId};
use crate::multi;
use crate::prefs::Prefs;
use crate::terminal_title::TerminalTitle;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Table,
    Detail,
    Log,
    Tree,
    /// Pulses and capacity: they bind their own keys.
    Panel,
}

impl Kind {
    fn scope(self) -> Scope {
        match self {
            Self::Table => Scope::Table,
            Self::Detail => Scope::Detail,
            Self::Log => Scope::Logs,
            Self::Tree => Scope::Xray,
            Self::Panel => Scope::Panels,
        }
    }
}

/// Dialog token of the column picker, which the controller never sees.
const COLUMNS_TOKEN: u64 = u64::MAX;

/// Per-view bookkeeping parallel to the shell's view stack.
struct ViewMeta {
    kind: Kind,
    /// The controller's name for the view; `None` for views it does not know
    /// (the placeholder, plugin output).
    id: Option<ViewId>,
    /// The unique view GVR of a table (hints are addressed by it).
    gvr: Option<Gvr>,
    hints: Vec<KeyHint>,
    /// Crumb title of a detail view (kept when its text is replaced).
    title: String,
    /// Text of a detail view (what `c` copies).
    text: Option<String>,
    /// Live detail views: where later content (and what to copy) comes from.
    feed: Option<DetailFeed>,
    /// Keys taken over by `override: true` plugins.
    overrides: Vec<Override>,
    /// Saved filters of a table's kind.
    saved: Vec<String>,
}

impl ViewMeta {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            id: None,
            gvr: None,
            hints: Vec::new(),
            title: String::new(),
            text: None,
            feed: None,
            overrides: Vec::new(),
            saved: Vec::new(),
        }
    }
}

/// The bookkeeping of one pane.
struct PaneViews {
    views: Vec<ViewMeta>,
    /// Only the placeholder: the first real view replaces it, so the depth
    /// matches the controller's view list.
    fresh: bool,
    /// The identity announced for the next push ([`UiCmd::Tag`]).
    tag: Option<Tag>,
    /// The last push was refused: what follows it is not for the top view.
    refused: bool,
}

/// See [`UiCmd::Tag`].
struct Tag {
    id: ViewId,
    under: Option<ViewId>,
    replaces: Option<ViewId>,
}

impl PaneViews {
    /// The identity of the topmost view that has one.
    fn identified(&self) -> Option<ViewId> {
        self.views.iter().rev().find_map(|v| v.id)
    }
}

impl PaneViews {
    fn placeholder() -> Self {
        Self {
            views: vec![ViewMeta::new(Kind::Detail)],
            fresh: true,
            tag: None,
            refused: false,
        }
    }
}

/// How to build the next table view.
#[derive(Default)]
struct Prepared {
    hide_completed: bool,
    columns: Option<k9rs_config::state::ColumnLayout>,
    filter: String,
    is_default: bool,
    selected: Option<(Option<String>, String)>,
    saved: Vec<String>,
}

/// Default key, action id and effect of the tab and pane keys.
const LAYOUT_KEYS: [(&str, &str, LayoutOp); 8] = [
    ("alt-t", "tab.new", LayoutOp::NewTab),
    ("alt-w", "tab.close", LayoutOp::CloseTab),
    ("}", "tab.next", LayoutOp::NextTab),
    ("{", "tab.prev", LayoutOp::PrevTab),
    (
        "alt-v",
        "pane.split_vertical",
        LayoutOp::Split(Split::SideBySide),
    ),
    (
        "alt-h",
        "pane.split_horizontal",
        LayoutOp::Split(Split::Stacked),
    ),
    ("alt-o", "pane.focus_next", LayoutOp::FocusNext),
    ("alt-q", "pane.close", LayoutOp::ClosePane),
];

/// See the module docs.
pub struct Root {
    shell: Shell,
    /// Parallel to the view stacks of the shell.
    panes: HashMap<PaneId, PaneViews>,
    /// The pane the controller's view commands are about.
    target: PaneId,
    ctl: UnboundedSender<CtlMsg>,
    ui_rx: UnboundedReceiver<UiCmd>,
    table_map: Arc<Keymap>,
    detail_map: Arc<Keymap>,
    logs_map: Arc<Keymap>,
    keys: Arc<Keys>,
    /// Follow-ups of controller commands, for the next action.
    later: Vec<Action>,
    /// The press being handled, for the keys the views pass back.
    press: Option<Press>,
    /// The environment `ctrl-s` finds the screen dump directory in.
    screen_dumps: Option<Env>,
    theme: Theme,
    chrome: ChromeOptions,
    mouse: bool,
    title: Option<TerminalTitle>,
    clipboard: Option<Box<dyn Clipboard>>,
    /// Open dialogs; the front one is shown and owns the keyboard.
    modals: VecDeque<(u64, Box<dyn Dialog>)>,
    /// An action is being prepared; keys are dropped.
    busy: bool,
    read_only: bool,
    prepared: Prepared,
    /// Initial sort of the next table (column, newest first).
    sort: Option<(String, bool)>,
    sort_probe: Option<k9rs_tui::SortProbe>,
    /// A key the command palette asked for.
    replay: Option<Key>,
    /// Tells the app a table's background job has finished.
    wake: Option<Wake>,
    hotkeys: Arc<Hotkeys>,
    prefs: Prefs,
}

/// Called from a worker thread when a table has a new result to draw.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

impl Root {
    /// A root showing a "connecting" placeholder until the controller pushes views.
    pub fn new(
        ctl: UnboundedSender<CtlMsg>,
        ui_rx: UnboundedReceiver<UiCmd>,
        theme: Theme,
        mouse: bool,
    ) -> Self {
        let table_map = Arc::new(actions::table_keymap());
        let detail_map = Arc::new(Keymap::detail());
        let logs_map = detail_map.clone();
        let mut shell = Shell::new(table_map.clone(), theme.clone());
        shell.push(Box::new(
            DetailView::new("k9rs", "Connecting…\n\nq quits", detail_map.clone())
                .with_theme(theme.clone()),
        ));
        Self {
            shell,
            panes: HashMap::from([(0, PaneViews::placeholder())]),
            target: 0,
            ctl,
            ui_rx,
            table_map,
            detail_map,
            logs_map,
            keys: Arc::default(),
            later: Vec::new(),
            press: None,
            screen_dumps: None,
            theme,
            chrome: ChromeOptions::default(),
            mouse,
            title: None,
            clipboard: None,
            modals: VecDeque::new(),
            busy: false,
            read_only: false,
            prepared: Prepared::default(),
            sort: None,
            sort_probe: None,
            replay: None,
            wake: None,
            hotkeys: Arc::default(),
            prefs: Prefs::default(),
        }
    }

    /// The chrome, logo and view settings.
    #[must_use]
    pub fn with_prefs(mut self, prefs: Prefs) -> Self {
        self.set_prefs(prefs);
        self
    }

    fn set_prefs(&mut self, prefs: Prefs) {
        // Unchanged settings keep what `ctrl-e` and `ctrl-g` toggled.
        if prefs.chrome != self.chrome {
            self.shell.set_options(prefs.chrome);
        }
        self.shell.header.art.clone_from(&prefs.logo);
        self.chrome = prefs.chrome;
        self.prefs = prefs;
        self.sync_full_screen();
    }

    fn sync_full_screen(&mut self) {
        let text = self
            .top()
            .is_some_and(|v| matches!(v.kind, Kind::Detail | Kind::Log));
        // Not the "connecting" placeholder.
        let fresh = self.focused_pane().is_none_or(|p| p.fresh);
        self.shell
            .set_full_screen(self.prefs.full_screen && text && !fresh);
    }

    /// Keep the terminal title in step with the context and namespace.
    #[must_use]
    pub fn with_terminal_title(mut self, title: TerminalTitle) -> Self {
        self.title = Some(title);
        self
    }

    /// `--readonly`: there is no cordon, so `c` copies on nodes too.
    #[must_use]
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// The keys of `hotkeys.yaml`.
    #[must_use]
    pub fn with_hotkeys(mut self, hotkeys: Arc<Hotkeys>) -> Self {
        self.hotkeys = hotkeys;
        self
    }

    /// The key bindings. Call before the first view is pushed.
    #[must_use]
    pub fn with_keys(mut self, keys: Arc<Keys>) -> Self {
        self.table_map = Arc::new(keys.table_keymap());
        self.detail_map = Arc::new(keys.detail_keymap());
        self.logs_map = Arc::new(keys.logs_keymap());
        // The placeholder view and the shell's own hints use them too.
        let mut shell =
            Shell::new(self.table_map.clone(), self.theme.clone()).with_options(self.chrome);
        shell.push(Box::new(
            DetailView::new("k9rs", "Connecting…\n\nq quits", self.detail_map.clone())
                .with_theme(self.theme.clone()),
        ));
        self.shell = shell;
        self.keys = keys;
        self.set_prefs(self.prefs.clone());
        self
    }

    /// Take over bindings read again while running. Views already open keep
    /// their scrolling keys; tables get the new ones.
    fn set_keys(&mut self, keys: Arc<Keys>) {
        self.table_map = Arc::new(keys.table_keymap());
        self.detail_map = Arc::new(keys.detail_keymap());
        self.logs_map = Arc::new(keys.logs_keymap());
        self.shell.set_keymap(&self.table_map);
        self.keys = keys;
    }

    /// Where saved tables go (`screenDumpDir`, else the state directory).
    #[must_use]
    pub fn with_screen_dumps(mut self, env: Env) -> Self {
        self.screen_dumps = Some(env);
        self
    }

    /// The clipboard `c` copies to.
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: Box<dyn Clipboard>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    /// Redraw as soon as a table's background filter or sort is done.
    #[must_use]
    pub fn with_wake(mut self, wake: Wake) -> Self {
        self.wake = Some(wake);
        self
    }

    /// Titles of the views (tests).
    pub fn depth(&self) -> usize {
        self.shell.depth()
    }

    /// The header as the user sees it (tests).
    pub fn header(&self) -> &k9rs_tui::chrome::HeaderInfo {
        &self.shell.header.info
    }

    /// Is a dialog open?
    pub fn has_dialog(&self) -> bool {
        !self.modals.is_empty()
    }

    fn focused(&self) -> PaneId {
        self.shell.layout().focused()
    }

    fn focused_pane(&self) -> Option<&PaneViews> {
        self.panes.get(&self.focused())
    }

    /// The view with the keys.
    fn top(&self) -> Option<&ViewMeta> {
        self.focused_pane()?.views.last()
    }

    fn top_mut(&mut self, pane: PaneId) -> Option<&mut ViewMeta> {
        self.panes.get_mut(&pane)?.views.last_mut()
    }

    /// The view of any pane whose table listens on `gvr`.
    fn view_mut(&mut self, gvr: &Gvr) -> Option<&mut ViewMeta> {
        self.panes
            .values_mut()
            .flat_map(|p| &mut p.views)
            .find(|m| m.gvr.as_ref() == Some(gvr))
    }

    fn placeholder_view(&self) -> Box<dyn Component> {
        Box::new(
            DetailView::new("k9rs", "Connecting…\n\nq quits", self.detail_map.clone())
                .with_theme(self.theme.clone()),
        )
    }

    fn push(&mut self, mut meta: ViewMeta, view: Box<dyn Component>) {
        let target = self.target;
        let Some(pane) = self.panes.get_mut(&target) else {
            // Closed while the controller was opening this.
            return;
        };
        if let Some(tag) = pane.tag.take() {
            let belongs = pane.fresh
                || match (tag.replaces, tag.under) {
                    (Some(old), _) => pane.identified() == Some(old),
                    (None, Some(under)) => pane.identified() == Some(under),
                    (None, None) => true,
                };
            pane.refused = !belongs;
            if !belongs {
                // The user left the view this was opened from.
                let _ = self.ctl.send(CtlMsg::Closed(vec![tag.id]));
                return;
            }
            meta.id = Some(tag.id);
            if let Some(old) = tag.replaces.filter(|_| !pane.fresh) {
                self.pop_view(target, old);
            }
        }
        let Some(pane) = self.panes.get_mut(&target) else {
            return;
        };
        if std::mem::replace(&mut pane.fresh, false) {
            // The header (session info, connection badge) outlives the views.
            self.shell.reset_views_in(target);
            pane.views.clear();
        }
        pane.views.push(meta);
        self.shell.push_in(target, view);
        self.sync_hints();
    }

    /// Drop view `id` of `pane` and whatever is above it.
    fn pop_view(&mut self, pane: PaneId, id: ViewId) {
        let Some(views) = self.panes.get_mut(&pane) else {
            return;
        };
        let Some(at) = views.views.iter().position(|v| v.id == Some(id)) else {
            return;
        };
        if at == 0 {
            // Nothing is left below: the next push takes over.
            views.fresh = true;
            return;
        }
        while views.views.len() > at && self.shell.pop_in(pane) {
            views.views.pop();
        }
        self.sync_hints();
    }

    /// Bring the views in step with the shell's tabs and panes.
    fn set_layout(&mut self, layout: Layout) {
        for id in self.shell.set_layout(layout) {
            let view = self.placeholder_view();
            self.shell.push_in(id, view);
        }
        self.sync_panes();
    }

    fn sync_panes(&mut self) {
        let layout = self.shell.layout();
        self.panes.retain(|id, _| layout.contains(*id));
        for id in layout.panes() {
            self.panes.entry(id).or_insert_with(PaneViews::placeholder);
        }
    }

    /// Change the tabs and panes and tell the controller; `then` is the
    /// command for a new pane.
    fn layout_op(&mut self, op: LayoutOp, then: Option<String>) -> Vec<Action> {
        let mut layout = self.shell.layout().clone();
        if !layout.apply(op) {
            let why = match op {
                LayoutOp::GoTab(n) if n > layout.tabs().len() => format!("no tab {n}"),
                LayoutOp::Split(_) => "no room for another pane".to_owned(),
                LayoutOp::CloseTab | LayoutOp::ClosePane => return vec![Action::Quit],
                _ => return Vec::new(),
            };
            return vec![Action::Status(why)];
        }
        self.snapshot();
        let new = layout.panes().find(|p| !self.panes.contains_key(p));
        self.set_layout(layout);
        self.layout_changed(new.map(|id| (id, then)));
        vec![Action::Render]
    }

    /// The focus or the panes changed.
    fn layout_changed(&mut self, open: Option<(PaneId, Option<String>)>) {
        self.sync_panes();
        self.sync_hints();
        let _ = self.ctl.send(CtlMsg::Layout {
            layout: self.shell.layout().clone(),
            open,
        });
    }

    /// The keys that work on tabs and panes, from every view.
    fn layout_key(&mut self, press: &Press) -> Option<Vec<Action>> {
        let k = normalize(press.key);
        let is = |spec: &str, id: &str| press.allows(id) && actions::single_key(spec) == Some(k);
        if let Some((_, _, op)) = LAYOUT_KEYS.iter().find(|(spec, id, _)| is(spec, id)) {
            return Some(self.layout_op(*op, None));
        }
        // With no tab `n` the key is left to the view (and to plugins).
        let tabs = self.shell.layout().tabs().len();
        let n = (1..=tabs.min(9)).find(|n| is(&format!("f{n}"), &format!("tab.go_{n}")))?;
        (tabs > 1).then(|| self.layout_op(LayoutOp::GoTab(n), None))
    }

    fn sync_hints(&mut self) {
        // What the user configured first: the footer drops from the end.
        let mut hints: Vec<KeyHint> = self
            .hotkeys
            .iter()
            .map(|h| {
                let what = if h.description.is_empty() {
                    &h.command
                } else {
                    &h.description
                };
                KeyHint::new(h.short_cut.to_lowercase(), what.clone())
            })
            .collect();
        hints.extend(self.top().into_iter().flat_map(|v| v.hints.clone()));
        self.shell.set_extra_hints(hints);
        if let Some(kind) = self.top().map(|v| v.kind) {
            let (keys, scope) = (self.keys.clone(), kind.scope());
            self.shell
                .set_relabel(Arc::new(move |hint| keys.relabel(scope, hint)));
        }
        self.sync_full_screen();
        if let Some(saved) = self.top().map(|v| v.saved.clone()) {
            self.shell.prompt_mut().set_saved_filters(&saved);
        }
    }

    fn detail_view(&self, title: &str, text: &str) -> DetailView {
        let mut v =
            DetailView::new(title, text, self.detail_map.clone()).with_theme(self.theme.clone());
        // Descriptions are plain text: a YAML highlighter would misread them.
        if !title.starts_with("describe ")
            && let Some(h) = SyntaxHighlighter::new(Language::detect(text), &self.theme)
        {
            v = v.with_highlighter(Box::new(h));
        }
        v
    }

    /// The shell owns the view; replace it in place (keeps depth).
    fn replace_detail(
        &mut self,
        view: Option<ViewId>,
        text: String,
        gutter: Option<Gutter>,
        feed: Option<DetailFeed>,
    ) {
        let target = self.target;
        let top = self.top_mut(target);
        // Closed (or covered) while the new text was on its way.
        if top.as_ref().is_none_or(|m| m.id != view) {
            return;
        }
        // A live view is rebuilt, or its feed would write over the new text.
        let live = top.as_ref().is_some_and(|m| m.feed.is_some());
        let title = top.map_or_else(|| "yaml".to_owned(), |v| v.title.clone());
        // In place, so that the scroll position stays.
        if gutter.is_none() && !live && self.shell.replace_top_text_in(target, &text) {
            if let Some(m) = self.top_mut(target) {
                m.text = Some(text);
            }
            return;
        }
        let id = view;
        if !self.shell.pop_in(target) {
            // `pop` keeps the last view; drop it so depth holds.
            self.shell.reset_views_in(target);
        }
        let mut v = self.detail_view(&title, &text);
        if let Some(g) = gutter {
            v = v.with_gutter(g);
        }
        if let Some(f) = &feed {
            v = v.with_feed(f.clone());
        }
        self.shell.push_in(target, Box::new(v));
        if let Some(m) = self.top_mut(target) {
            m.id = id;
            m.text = Some(text);
            m.feed = feed;
        }
    }

    fn set_theme(&mut self, theme: Theme) {
        self.shell.set_theme(theme.clone());
        self.theme = theme;
    }

    fn drain_ui(&mut self) {
        while let Ok(cmd) = self.ui_rx.try_recv() {
            match cmd {
                UiCmd::PushTable { gvr, title } => {
                    let prepared = std::mem::take(&mut self.prepared);
                    let mut v = TableView::new(gvr.clone(), self.table_map.clone())
                        .with_title(title)
                        .with_theme(self.theme.clone())
                        .with_mouse(self.mouse)
                        .with_levels(self.prefs.levels)
                        .with_hide_completed(prepared.hide_completed)
                        .on_hide_completed({
                            let (ctl, resource) = (self.ctl.clone(), gvr.resource.clone());
                            move |hide| {
                                let resource = resource.clone();
                                let _ = ctl.send(CtlMsg::HideCompleted { resource, hide });
                            }
                        })
                        .with_column_layout(prepared.columns)
                        .with_filter(&prepared.filter, prepared.is_default);
                    if let Some(wake) = &self.wake {
                        v = v.with_wake(wake.clone());
                    }
                    if let Some((column, newest_first)) = self.sort.take() {
                        v = v.with_sort(column, newest_first);
                    }
                    if let Some(probe) = self.sort_probe.take() {
                        v = v.with_sort_probe(probe);
                    }
                    if let Some((ns, name)) = prepared.selected {
                        v = v.with_selection(ns, name);
                    }
                    let meta = ViewMeta {
                        gvr: Some(gvr),
                        saved: prepared.saved,
                        ..ViewMeta::new(Kind::Table)
                    };
                    self.push(meta, Box::new(v));
                }
                UiCmd::PushDetail { title, text } => {
                    let v = self.detail_view(&title, &text);
                    let meta = ViewMeta {
                        title,
                        text: Some(text),
                        ..ViewMeta::new(Kind::Detail)
                    };
                    self.push(meta, Box::new(v));
                }
                UiCmd::PushLog(log) => {
                    log.lock().set_keymap(self.logs_map.clone());
                    if let Some(wake) = &self.wake {
                        log.lock().set_wake(wake.clone());
                    }
                    self.push(ViewMeta::new(Kind::Log), Box::new(SharedLogView(log)));
                }
                UiCmd::OpenPrompt(text) => self.shell.open_command(&text),
                UiCmd::PushPulses(v) => {
                    v.lock().set_levels(self.prefs.levels);
                    self.push(ViewMeta::new(Kind::Panel), Box::new(v));
                }
                UiCmd::PushCapacity(v) => {
                    v.lock().set_levels(self.prefs.levels);
                    self.push(ViewMeta::new(Kind::Panel), Box::new(v));
                }
                UiCmd::SetDetailText { view, text } => {
                    self.replace_detail(view, text, None, None);
                }
                UiCmd::SetDiff {
                    view,
                    text,
                    gutter,
                    feed,
                } => self.replace_detail(view, text, Some(gutter), Some(feed)),
                UiCmd::Tag {
                    id,
                    under,
                    replaces,
                } => {
                    if let Some(p) = self.panes.get_mut(&self.target) {
                        p.tag = Some(Tag {
                            id,
                            under,
                            replaces,
                        });
                        p.refused = false;
                    }
                }
                UiCmd::PushDiff {
                    title,
                    text,
                    gutter,
                    feed,
                } => {
                    let mut v = self.detail_view(&title, &text).with_gutter(gutter);
                    if let Some(f) = &feed {
                        v = v.with_feed(f.clone());
                    }
                    let meta = ViewMeta {
                        title,
                        feed,
                        text: Some(text),
                        ..ViewMeta::new(Kind::Detail)
                    };
                    self.push(meta, Box::new(v));
                }
                UiCmd::PushSchema(view) => {
                    self.push(ViewMeta::new(Kind::Panel), Box::new(view));
                }
                UiCmd::PushTree(tree) => {
                    self.push(ViewMeta::new(Kind::Tree), Box::new(tree));
                }
                UiCmd::Target(pane) => self.target = pane,
                UiCmd::SetLayout(layout) => {
                    self.set_layout(layout);
                    self.sync_hints();
                }
                UiCmd::Layout { op, then } => {
                    // Its follow-ups are a status line or quitting.
                    let out = self.layout_op(op, then);
                    self.later.extend(out);
                }
                UiCmd::SetFilter(text) => {
                    if self.panes.get(&self.target).is_some_and(|p| p.refused) {
                        continue;
                    }
                    let out = self.shell.set_filter_in(self.target, &text);
                    self.later.extend(out);
                }
                UiCmd::ResetAll => {
                    if let Some(p) = self.panes.get_mut(&self.target) {
                        p.fresh = true;
                    }
                    self.busy = false;
                    self.prepared = Prepared::default();
                    self.sort = None;
                    self.sort_probe = None;
                }
                UiCmd::PopView(id) => self.pop_view(self.target, id),
                UiCmd::PrepareTable {
                    filter,
                    is_default,
                    selected,
                    saved,
                    hide_completed,
                    columns,
                } => {
                    self.prepared = Prepared {
                        hide_completed,
                        columns,
                        filter,
                        is_default,
                        selected,
                        saved,
                    };
                }
                UiCmd::SavedFilters(saved) => {
                    if let Some(v) = self.top_mut(self.target) {
                        v.saved = saved;
                    }
                    self.sync_hints();
                }
                UiCmd::ReadOnly(on) => self.read_only = on,
                UiCmd::Hotkeys(hotkeys) => {
                    self.hotkeys = hotkeys;
                    self.sync_hints();
                }
                UiCmd::Prefs(prefs) => self.set_prefs(prefs),
                UiCmd::Resort {
                    view,
                    column,
                    newest_first,
                } => self.shell.resort(&view, &column, newest_first),
                UiCmd::Keys(keys) => self.set_keys(keys),
                UiCmd::Mouse(on) => {
                    self.mouse = on;
                    self.shell.set_mouse(on);
                }
                UiCmd::SortProbe(probe) => self.sort_probe = Some(probe),
                UiCmd::PrepareSort {
                    column,
                    newest_first,
                } => self.sort = Some((column, newest_first)),
                UiCmd::Replay(k) => self.replay = Some(k),
                UiCmd::Theme(theme) => self.set_theme(*theme),
                UiCmd::Busy(busy) => self.busy = busy,
                UiCmd::Overrides { view, keys } => {
                    if let Some(m) = self.view_mut(&view) {
                        m.overrides = keys;
                    }
                }
                UiCmd::Header(h) => {
                    if let Some(t) = &mut self.title {
                        t.set(&h.context, &h.namespace);
                    }
                    self.shell.header.info = h;
                }
                UiCmd::Rbac(r) => self.shell.header.info.rbac = r,
                UiCmd::Completions(w) => self.shell.prompt_mut().set_completions(w),
                UiCmd::Dialog { token, mut dialog } => {
                    dialog.set_theme(&self.theme);
                    self.busy = false;
                    self.modals.push_back((token, dialog));
                }
                UiCmd::CloseDialog(token) => self.modals.retain(|(t, _)| *t != token),
                UiCmd::Hints { view, hints } => {
                    if let Some(m) = self.view_mut(&view) {
                        m.hints = hints;
                    }
                    self.sync_hints();
                }
            }
        }
    }

    fn sync_depth(&mut self) {
        let (depth, focused) = (self.shell.depth(), self.focused());
        let Some(pane) = self.panes.get_mut(&focused) else {
            return;
        };
        if !pane.fresh && depth < pane.views.len() {
            let closed = pane.views.drain(depth..).filter_map(|v| v.id).collect();
            self.sync_hints();
            let _ = self.ctl.send(CtlMsg::Closed(closed));
        }
    }

    /// Copy `text` and say so on the status line. Most of it comes from the
    /// cluster and may be pasted into a shell, so control, bidi and zero-width
    /// characters are made visible here, for every copy.
    fn copy(&mut self, what: &str, text: &str) -> Vec<Action> {
        // Windows line endings (decoded Secrets) are line ends, not hazards.
        let text = if text.contains("\r\n") {
            Cow::Owned(text.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(text)
        };
        let text = escape_untrusted(&text);
        let Some(cb) = &mut self.clipboard else {
            return vec![Action::Error("no clipboard available".into())];
        };
        vec![match cb.copy(&text) {
            Ok(Method::System) => Action::Status(format!("copied {what}")),
            Ok(Method::Osc52) => Action::Status(format!("copied {what} (via terminal)")),
            Err(e) => Action::Error(format!("copy failed: {e}")),
        }]
    }

    /// Send `msg` as being about the view on screen.
    fn send_on_view(&self, msg: CtlMsg) {
        let pane = self.focused_pane();
        let top = pane.and_then(|p| p.views.last()).and_then(|v| v.id);
        // A view the controller does not know (plugin output) over ones it
        // does: it matches none of them.
        let view = top.or_else(|| pane.and_then(PaneViews::identified).map(|_| 0));
        let _ = self.ctl.send(match view {
            Some(view) => CtlMsg::On {
                view,
                msg: Box::new(msg),
            },
            None => msg,
        });
    }

    /// Tell the controller where the cursor is before leaving the view.
    fn snapshot(&self) {
        if let Some(s) = self.shell.selection() {
            self.send_on_view(CtlMsg::Snapshot {
                filter: s.filter,
                selected: s.key,
            });
        }
    }

    /// The top view's GVR (rows of mixed views need it to name their kind).
    fn top_gvr(&self) -> Option<&Gvr> {
        self.top().and_then(|v| v.gvr.as_ref())
    }

    /// Route shell follow-ups: selections, commands and unbound keys go to the controller.
    fn process(&mut self, out: Vec<Action>) -> Vec<Action> {
        let mut keep = Vec::new();
        for a in out {
            match a {
                Action::Command(c) => {
                    self.snapshot();
                    let _ = self.ctl.send(CtlMsg::Command(c));
                }
                Action::Select(key) if self.top().is_some_and(|v| v.kind == Kind::Tree) => {
                    self.send_on_view(CtlMsg::Node(key));
                }
                Action::Select(key) => {
                    self.snapshot();
                    let marked: Vec<String> = self
                        .shell
                        .selection()
                        .map(|s| s.marked)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|k| k.name)
                        .collect();
                    let namespaces = self.top_gvr().is_some_and(|g| g.resource == "namespaces");
                    self.send_on_view(if namespaces && !marked.is_empty() {
                        CtlMsg::Namespaces(marked)
                    } else {
                        CtlMsg::Select {
                            key: multi::row_ref(self.top_gvr(), &key),
                            intent: Intent::Drill,
                        }
                    });
                }
                Action::Key(k) => keep.extend(self.unhandled_key(k)),
                other => keep.push(other),
            }
        }
        keep
    }

    /// A key the top view did not bind.
    fn unhandled_key(&mut self, k: Key) -> Vec<Action> {
        let kind = self.top().map(|v| v.kind);
        if !matches!(kind, Some(Kind::Table | Kind::Tree)) {
            return Vec::new();
        }
        let press = self
            .press
            .clone()
            .filter(|p| p.key == k)
            .unwrap_or_else(|| Press::plain(k));
        let selection = self.shell.selection().unwrap_or_default();
        let overridden = press.plugins && self.overridden(k, &selection);
        let plain = !k.ctrl && !k.alt && !overridden;
        let intent = match k.code {
            KeyCode::Char('y') if plain && press.allows("yaml") => Some(Intent::Yaml),
            KeyCode::Char('d') if plain && press.allows("describe") => Some(Intent::Describe),
            KeyCode::Char('l') if plain && press.allows("logs") => Some(Intent::Logs),
            KeyCode::Char('p') if plain && press.allows("logs_previous") => {
                Some(Intent::PreviousLogs)
            }
            KeyCode::Char('x') if plain && press.allows("decode") => Some(Intent::Decode),
            KeyCode::Char('E') if plain && press.allows("table.events") => Some(Intent::Events),
            KeyCode::Char('c')
                if plain
                    && press.allows("table.copy")
                    && !(self.cordons(&selection) && press.allows("cordon")) =>
            {
                return self.copy_name(&selection);
            }
            KeyCode::Char('n') if plain && press.allows("table.copy_namespace") => {
                match self.row_namespace(&selection, "table.copy_namespace") {
                    Some(ns) => return self.copy(&format!("namespace {ns:?}"), &ns),
                    None => None,
                }
            }
            KeyCode::Char('w') if plain && press.allows("table.warp") => {
                if let Some(namespace) = self.row_namespace(&selection, "table.warp") {
                    self.snapshot();
                    self.send_on_view(CtlMsg::Warp(namespace));
                    return Vec::new();
                }
                None
            }
            KeyCode::Char(c) if plain => self.related_intent(c, &press, &selection),
            _ => None,
        };
        if k.ctrl && k.code == KeyCode::Char('o') && !overridden && press.allows("table.explain") {
            let row = selection.key.as_ref();
            let row = row.map(|key| multi::row_ref(self.top_gvr(), key));
            self.snapshot();
            self.send_on_view(CtlMsg::Explain(row));
            return Vec::new();
        }
        let msg = match (intent, &selection.key) {
            (Some(intent), Some(key)) => {
                self.snapshot();
                CtlMsg::Select {
                    key: if kind == Some(Kind::Tree) {
                        format!("{}|{key}", key.gvr)
                    } else {
                        multi::row_ref(self.top_gvr(), key)
                    },
                    intent,
                }
            }
            (Some(intent), None) => {
                let what = match intent {
                    Intent::Yaml => "YAML",
                    Intent::Describe => "Describe",
                    Intent::Logs => "Logs",
                    Intent::PreviousLogs => "Previous logs",
                    Intent::Decode => "Decode",
                    Intent::Events => "Events",
                    Intent::Drill => "Open",
                    Intent::Copy => "Copy",
                    Intent::ShowNode => "Show node",
                    Intent::ShowForwards => "Show port-forwards",
                    Intent::JumpOwner => "Jump owner",
                    Intent::ReplicaSets => "ReplicaSets",
                    Intent::UsedBy => "Used by",
                };
                return vec![Action::Status(crate::actions::no_row(what))];
            }
            (None, _) => CtlMsg::Key { press, selection },
        };
        self.send_on_view(msg);
        Vec::new()
    }

    /// The k9s keys that lead to a related object. `None` where the row's
    /// kind has no such action, so that a plugin can have the key.
    fn related_intent(&self, key: char, press: &Press, selection: &Selection) -> Option<Intent> {
        let (id, intent) = match key {
            'o' => ("show_node", Intent::ShowNode),
            'f' => ("show_forwards", Intent::ShowForwards),
            'J' => ("jump_owner", Intent::JumpOwner),
            'z' => ("replicasets", Intent::ReplicaSets),
            'u' => ("used_by", Intent::UsedBy),
            _ => return None,
        };
        let view = self.top_gvr()?;
        let row_kind = selection
            .key
            .as_ref()
            .and_then(|k| multi::row_kind(view, k));
        // A tree node knows its own kind; a row of a mixed view says it.
        let resource = match (row_kind, self.top().map(|v| v.kind), &selection.key) {
            (Some(kind), ..) => kind.rsplit('/').next().unwrap_or(kind),
            (None, Some(Kind::Tree), Some(k)) => k.gvr.resource.as_str(),
            _ => view.resource.as_str(),
        };
        (press.allows(id) && self.keys.applies(id, resource)).then_some(intent)
    }

    /// The namespace of the selected row, where `id` works on it.
    fn row_namespace(&self, selection: &Selection, id: &str) -> Option<String> {
        let resource = &self.top_gvr()?.resource;
        let row = selection.key.as_ref()?;
        self.keys
            .applies(id, resource)
            .then(|| row.namespace.clone())
            .flatten()
    }

    /// A key the user's files give a meaning to: it wins over the views' own
    /// bindings (only `override: true` entries can collide with those).
    fn configured_key(&mut self, k: Key) -> Option<Vec<Action>> {
        if let Some(h) = self.hotkeys.get(k) {
            let (command, keep_history) = (h.command.clone(), h.keep_history);
            self.snapshot();
            let selected = self.shell.selection().and_then(|s| s.key);
            let header = &self.shell.header.info;
            let (name, namespace) = selected.map_or_else(
                || (String::new(), header.namespace.clone()),
                |key| {
                    let ns = key.namespace.unwrap_or_else(|| header.namespace.clone());
                    (key.name, ns)
                },
            );
            let command = hotkeys::substitute(
                &command,
                &[
                    ("NAME", &name),
                    ("NAMESPACE", &namespace),
                    ("CONTEXT", &header.context),
                    ("CLUSTER", &header.cluster),
                ],
            );
            let _ = self.ctl.send(CtlMsg::Hotkey {
                command,
                keep_history,
            });
            return Some(vec![Action::Render]);
        }
        // Plugin overrides of keys the table binds itself (sort, movement).
        let selection = self.shell.selection().unwrap_or_default();
        let taken = self.top()?.kind == Kind::Table && self.overridden(k, &selection);
        taken.then(|| self.unhandled_key(k))
    }

    /// Is `k` a plugin's on the selected row of the top view?
    fn overridden(&self, k: Key, selection: &Selection) -> bool {
        self.top_gvr().zip(self.top()).is_some_and(|(view, meta)| {
            let selected = selection.key.as_ref();
            actions::overridden(&meta.overrides, view, selected, normalize(k))
        })
    }

    /// Does `c` mean *cordon* (not copy) on the selected row?
    fn cordons(&self, selection: &Selection) -> bool {
        let gvr = self.top_gvr();
        // Rows of a mixed view say their own kind.
        let kind = gvr
            .zip(selection.key.as_ref())
            .and_then(|(v, k)| multi::row_kind(v, k));
        !self.read_only
            && kind.map_or_else(
                || gvr.is_some_and(|g| g.resource == "nodes"),
                |k| k == Gvr::nodes().to_string(),
            )
    }

    fn copy_name(&mut self, selection: &Selection) -> Vec<Action> {
        match &selection.key {
            Some(k) => self.copy(&format!("{:?}", k.name), &k.name),
            None => vec![Action::Status(crate::actions::no_row("Copy"))],
        }
    }

    /// `shift-c`: choose the columns of the top table.
    fn pick_columns(&mut self) -> Vec<Action> {
        let Some(columns) = self.shell.column_choices() else {
            return vec![Action::Status("no columns to choose here".into())];
        };
        let mut dialog = ColumnsDialog::new(columns);
        dialog.set_theme(&self.theme);
        self.modals.push_back((COLUMNS_TOKEN, Box::new(dialog)));
        vec![Action::Render]
    }

    fn choose_columns(&mut self, layout: Option<k9rs_config::state::ColumnLayout>) {
        self.shell.set_column_layout(layout.clone());
        if let Some(gvr) = self.top_gvr() {
            let resource = gvr.resource.clone();
            let _ = self.ctl.send(CtlMsg::SaveColumns { resource, layout });
        }
    }

    fn dialog_key(&mut self, k: Key) -> Vec<Action> {
        let Some((token, dialog)) = self.modals.front_mut() else {
            return Vec::new();
        };
        let token = *token;
        let value = match dialog.handle_key(&k) {
            DialogEvent::Pending => return vec![Action::Render],
            DialogEvent::Cancel => None,
            DialogEvent::Submit(v) => Some(v),
        };
        self.modals.pop_front();
        // The column picker is the UI's own; only the choice is saved.
        if token == COLUMNS_TOKEN {
            if let Some(DialogValue::Columns(layout)) = value {
                self.choose_columns(layout);
            }
            return vec![Action::Render];
        }
        let _ = self.ctl.send(CtlMsg::Dialog { token, value });
        vec![Action::Render]
    }

    fn on_key(&mut self, k: Key) -> Vec<Action> {
        if self.has_dialog() {
            return self.dialog_key(k);
        }
        if self.busy && !(k.ctrl && k.code == KeyCode::Char('c')) {
            if k.code != KeyCode::Esc {
                return Vec::new();
            }
            self.busy = false;
            let _ = self.ctl.send(CtlMsg::CancelAction);
            return vec![Action::Render];
        }
        let prompt = self.shell.prompt().mode();
        if prompt.is_none()
            && !(k.ctrl && k.code == KeyCode::Char('c'))
            && let Some(out) = self.configured_key(k)
        {
            return out;
        }
        if prompt == Some(PromptMode::Filter) && k.ctrl && k.code == KeyCode::Char('s') {
            let text = self.shell.prompt().text().to_owned();
            self.send_on_view(CtlMsg::SaveFilter(text));
            // Accept the filter too: the prompt would hide the confirmation.
            let out = self
                .shell
                .handle_action(&Action::Key(Key::new(KeyCode::Enter)));
            return self.process(out);
        }
        if prompt.is_some() {
            let out = self.shell.handle_action(&Action::Key(k));
            // An accepted filter is part of what the pane shows.
            if prompt == Some(PromptMode::Filter) && self.shell.prompt().mode().is_none() {
                self.snapshot();
            }
            return self.process(out);
        }
        // A key the tree does not use acts on the node, as on a table row.
        let press = if let Some(resource) = self.node_resource(k) {
            self.keys.press(Scope::Table, &resource, k)
        } else {
            let (scope, resource) = self.top().map_or((Scope::Table, ""), |v| {
                let resource = v.gvr.as_ref().map_or("", |g| g.resource.as_str());
                (v.kind.scope(), resource)
            });
            self.keys.press(scope, resource, k)
        };
        self.press = Some(press.clone());
        let out = self.pressed(&press);
        self.press = None;
        out
    }

    /// The resource of the tree node `k` would act on: `None` outside trees and
    /// for the tree's own keys.
    fn node_resource(&self, k: Key) -> Option<String> {
        let tree = self.top().is_some_and(|v| v.kind == Kind::Tree);
        if !tree || self.keys.binds(Scope::Xray, k) {
            return None;
        }
        Some(self.shell.selection()?.key?.gvr.resource.clone())
    }

    /// A key outside prompts and dialogs, already translated to the default
    /// key of the action it stands for.
    fn pressed(&mut self, press: &Press) -> Vec<Action> {
        let k = press.key;
        let top = self.top().map_or(Kind::Table, |v| v.kind);
        if !press.builtin {
            // Every built-in moved away: a plugin may have it (tables only).
            return self.unhandled_key(k);
        }
        let is = |spec: &str, id: &str| {
            press.allows(id) && actions::single_key(spec) == Some(normalize(k))
        };
        if let Some(out) = self.layout_key(press) {
            return out;
        }
        // ctrl-k is *kill* on pod tables, so the palette is on ctrl-p.
        if is("ctrl-p", "palette") {
            self.open_palette();
            return Vec::new();
        }
        if is("?", "help") {
            return self.toggle_view("help");
        }
        if is("ctrl-a", "aliases") {
            return self.toggle_view("aliases");
        }
        let pinned = (1..=9u8).find(|n| is(&format!("alt-{n}"), &format!("context.pinned_{n}")));
        if let Some(n) = pinned {
            self.snapshot();
            let _ = self.ctl.send(CtlMsg::PinnedContext(usize::from(n - 1)));
            return Vec::new();
        }
        // In a tree `-` collapses; the history keeps it everywhere else (or on
        // whatever key `history.last` was moved to).
        let collapses = top == Kind::Tree && press.allows("xray.collapse");
        if is("-", "history.last") && !collapses {
            self.snapshot();
            let _ = self.ctl.send(CtlMsg::LastView);
            return Vec::new();
        }
        if is("ctrl-e", "header.toggle") {
            self.shell.toggle_header();
            return vec![Action::Render];
        }
        if is("ctrl-g", "crumbs.toggle") {
            self.shell.toggle_crumbs();
            return vec![Action::Render];
        }
        if top == Kind::Table && is("shift-c", "table.columns") {
            return self.pick_columns();
        }
        if top == Kind::Table && is("ctrl-s", "table.save") {
            return self.save_table();
        }
        // Same keys as k9s.
        if is("[", "history.back") || is("]", "history.forward") {
            self.snapshot();
            let back = k.code == KeyCode::Char('[');
            let _ = self
                .ctl
                .send(if back { CtlMsg::Back } else { CtlMsg::Forward });
            return Vec::new();
        }
        if is("esc", "view.back") {
            self.snapshot();
        }
        if is("q", "view.quit") {
            return if self.shell.depth() <= 1 {
                if self.shell.layout().has_several_panes() {
                    self.layout_op(LayoutOp::ClosePane, None)
                } else {
                    vec![Action::Quit]
                }
            } else {
                self.close_view()
            };
        }
        let msg = match (top, k.code) {
            (Kind::Detail, KeyCode::Char('o')) if k.ctrl && press.allows("detail.explain") => {
                Some(CtlMsg::Explain(None))
            }
            _ if k.ctrl || k.alt => None,
            (Kind::Detail, KeyCode::Char('D')) if press.allows("detail.diff") => {
                Some(CtlMsg::ToggleDiff)
            }
            (Kind::Detail, KeyCode::Char('a')) if press.allows("detail.values") => {
                Some(CtlMsg::ToggleValues)
            }
            (Kind::Detail, KeyCode::Char('m')) if press.allows("detail.managed") => {
                Some(CtlMsg::ToggleManaged)
            }
            (Kind::Detail, KeyCode::Char('x')) if press.allows("detail.decode") => {
                Some(CtlMsg::ToggleDecode)
            }
            (Kind::Detail, KeyCode::Char('c')) if press.allows("detail.copy") => {
                // A live view copies what it shows now.
                let text = self.top().and_then(|v| {
                    v.feed
                        .as_ref()
                        .and_then(DetailFeed::text)
                        .or(v.text.clone())
                });
                return text.map_or_else(Vec::new, |t| self.copy("view", &t));
            }
            (Kind::Log, KeyCode::Char(c)) => match Window::from_key(c) {
                Some(w) => {
                    self.send_on_view(CtlMsg::LogWindow(w));
                    return vec![Action::Render];
                }
                None => None,
            },
            _ => None,
        };
        if let Some(msg) = msg {
            self.send_on_view(msg);
            return Vec::new();
        }
        let out = self.shell.handle_action(&Action::Key(k));
        self.process(out)
    }

    /// Close the top view, as Esc on an unfiltered one does.
    fn close_view(&mut self) -> Vec<Action> {
        self.snapshot();
        let out = self
            .shell
            .handle_action(&Action::Key(Key::new(KeyCode::Esc)));
        self.process(out)
    }

    /// `?` and `ctrl-a`: open the view, or close it when it is on top (k9s).
    fn toggle_view(&mut self, name: &str) -> Vec<Action> {
        if self.top_gvr().is_some_and(|g| g.resource == name) {
            // The first Esc only clears a filter.
            let filtered = self.shell.selection().is_some_and(|s| !s.filter.is_empty());
            let mut out = self.close_view();
            if filtered {
                out.extend(self.close_view());
            }
            return out;
        }
        self.snapshot();
        let _ = self.ctl.send(CtlMsg::Command(name.to_owned()));
        Vec::new()
    }

    fn open_palette(&mut self) {
        self.snapshot();
        let top = self.top();
        let kind = top.map_or(Kind::Table, |v| v.kind);
        let mut hints = top.map_or_else(Vec::new, |v| v.hints.clone());
        if kind == Kind::Table {
            hints.extend(palette_keys(self.top_gvr()).into_iter().filter_map(|h| {
                let key = self.keys.relabel(Scope::Table, &h.key)?;
                Some(KeyHint {
                    denied: h.denied,
                    ..KeyHint::new(key, h.desc)
                })
            }));
        }
        let _ = self.ctl.send(CtlMsg::Palette { hints });
    }

    /// `ctrl-s`: the table as CSV, named like k9s' screen dumps.
    fn save_table(&mut self) -> Vec<Action> {
        let (Some(env), Some(csv)) = (&self.screen_dumps, self.shell.export_csv()) else {
            return vec![Action::Error("nowhere to save the table".into())];
        };
        let header = &self.shell.header.info;
        let dir = paths::screen_dump_dir(
            env,
            &self.prefs.screen_dump_dir,
            Some((&header.cluster, &header.context)),
        );
        let resource = self.top_gvr().map_or("table", |g| g.resource.as_str());
        // Cluster-scoped rows carry no namespace, and neither does the name.
        let cluster_wide = self
            .shell
            .selection()
            .and_then(|s| s.key)
            .is_some_and(|k| k.namespace.is_none());
        let namespace = if cluster_wide {
            None
        } else {
            Some(header.namespace.as_str())
        };
        match write_dump(&dir, resource, namespace, &csv) {
            Ok(path) => vec![Action::Status(format!("saved {}", path.display()))],
            Err(e) => vec![Action::Error(format!("cannot save the table: {e}"))],
        }
    }
}

/// Write `<resource>[-<namespace>]-<nanos>.csv` in `dir`, readable by the
/// user only. Cell text comes from the cluster, so control and hidden
/// characters are written as `<U+XXXX>`.
fn write_dump(
    dir: &Path,
    resource: &str,
    namespace: Option<&str>,
    csv: &str,
) -> std::io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let stem = match namespace {
        Some(ns) => format!("{resource}-{ns}-{nanos}"),
        None => format!("{resource}-{nanos}"),
    };
    let path = dir.join(format!(
        "{}.csv",
        paths::sanitize_name(&stem).to_lowercase()
    ));
    write_new_private(&path, escape_untrusted(csv).as_bytes())?;
    Ok(path)
}

impl Component for Root {
    fn redraws(&self, action: &Action) -> bool {
        match action {
            // Only the top view of each pane on screen is drawn.
            Action::TableDelta(gvr, _) | Action::SetColumns(gvr, _) => {
                self.shell.layout().visible().iter().any(|id| {
                    let top = self.panes.get(id).and_then(|p| p.views.last());
                    top.is_some_and(|v| v.gvr.as_ref() == Some(gvr))
                })
            }
            _ => true,
        }
    }

    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        self.drain_ui();
        let mut later = std::mem::take(&mut self.later);
        if let Some(k) = self.replay.take() {
            let mut out = self.on_key(k);
            self.sync_depth();
            if *action == Action::Render {
                out.append(&mut later);
                return out;
            }
        }
        let mut out = match action {
            Action::Key(k) => self.on_key(*k),
            Action::Paste(t) => self.handle_paste(t),
            Action::Mouse(m) => {
                let ev = match *m {
                    MouseAction::Click { col, row } => MouseInput::Click { col, row },
                    MouseAction::ScrollUp => MouseInput::ScrollUp,
                    MouseAction::ScrollDown => MouseInput::ScrollDown,
                };
                self.handle_mouse(&ev)
            }
            other => {
                let out = self.shell.handle_action(other);
                self.process(out)
            }
        };
        self.sync_depth();
        out.append(&mut later);
        out
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.drain_ui();
        self.shell.draw(frame, area);
        if let Some((_, dialog)) = self.modals.front_mut() {
            dialog.draw(frame, area);
        } else if self.busy && area.height >= 2 {
            // Over the status line, just above the footer.
            let line = Rect::new(area.x, area.bottom() - 2, area.width, 1);
            frame.render_widget(Clear, line);
            let hint = Span::styled("working… (esc cancels)", self.theme.flash_info);
            frame.render_widget(Paragraph::new(hint).style(self.theme.body), line);
        }
    }

    fn handle_paste(&mut self, text: &str) -> Vec<Action> {
        if let Some((_, dialog)) = self.modals.front_mut() {
            dialog.handle_paste(text);
            return vec![Action::Render];
        }
        if self.busy {
            return Vec::new();
        }
        self.shell.handle_paste(text)
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        if self.has_dialog() || self.busy {
            return Vec::new();
        }
        let (focused, tab) = (self.focused(), self.shell.layout().active());
        // Before the click can move the focus away from the view.
        if matches!(event, MouseInput::Click { .. }) {
            self.snapshot();
        }
        let out = self.shell.handle_mouse(event);
        if (focused, tab) != (self.focused(), self.shell.layout().active()) {
            // Before anything the click selected.
            self.layout_changed(None);
        }
        // A double click selects, like Enter.
        self.process(out)
    }

    fn title(&self) -> String {
        self.shell.title()
    }
}

/// Built-in table keys the palette lists besides the view's actions.
fn palette_keys(view: Option<&Gvr>) -> Vec<KeyHint> {
    let mut keys = vec![
        ("y", "YAML"),
        ("d", "Describe"),
        ("shift-e", "Events"),
        ("ctrl-o", "Explain"),
        ("shift-w", "Mark warnings"),
        ("c", "Copy name"),
        ("ctrl-w", "Wide columns"),
        ("[", "Back"),
        ("]", "Forward"),
    ];
    if view.is_some_and(|g| g.resource == "pods") {
        keys.extend([("l", "Logs"), ("shift-h", "Hide/show completed")]);
    }
    keys.into_iter().map(|(k, d)| KeyHint::new(k, d)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::{CellValue, ColumnSpec, Delta, Gvr, Health, ObjectKey, Row};
    use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

    #[test]
    fn saved_tables_show_control_and_hidden_characters() {
        let dir = tempfile::tempdir().expect("tempdir");
        let csv = "NAME,NOTE\nweb,\"a\u{1b}[2J\u{202e}b\u{200b}\r\nc\td\"\n";
        let path = write_dump(dir.path(), "pods", Some("ns"), csv).expect("saved");
        assert_eq!(
            std::fs::read_to_string(path).expect("read"),
            "NAME,NOTE\nweb,\"a<U+001B>[2J<U+202E>b<U+200B><U+000D>\nc\td\"\n"
        );
    }

    fn key(c: char) -> Action {
        Action::Key(Key::new(KeyCode::Char(c)))
    }

    fn root_with_table() -> (Root, UnboundedReceiver<CtlMsg>) {
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
        let gvr = Gvr::new("k9rs.view", "1", "pods");
        ui_tx.send(UiCmd::ResetAll).unwrap();
        ui_tx
            .send(UiCmd::PushTable {
                gvr: gvr.clone(),
                title: "pods".into(),
            })
            .unwrap();
        root.handle_action(&Action::Render);
        root.handle_action(&Action::SetColumns(
            gvr.clone(),
            vec![ColumnSpec::text("NAME")],
        ));
        let row = Row {
            key: ObjectKey::new(gvr.clone(), Some("ns".into()), "web"),
            cells: vec![CellValue::Text("web".into())],
            health: Health::Ok,
            labels: k9rs_core::Labels::default(),
        };
        root.handle_action(&Action::TableDelta(gvr, Delta::reset([row])));
        (root, ctl_rx)
    }

    #[test]
    fn row_keys_become_select_messages() {
        let (mut root, mut rx) = root_with_table();
        assert_eq!(root.depth(), 1);
        root.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        for c in ['y', 'd', 'l', 'p', 'x'] {
            root.handle_action(&key(c));
        }
        let want = [
            Intent::Drill,
            Intent::Yaml,
            Intent::Describe,
            Intent::Logs,
            Intent::PreviousLogs,
            Intent::Decode,
        ]
        .map(|intent| CtlMsg::Select {
            key: "ns/web".into(),
            intent,
        });
        assert_eq!(ctl_msgs(&mut rx), want);
    }

    /// A table (view 1) with a detail view (view 2) on it.
    fn root_with_detail() -> (Root, UnboundedSender<UiCmd>, UnboundedReceiver<CtlMsg>) {
        let (ctl_tx, ctl_rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
        ui_tx.send(tag(1, None, None)).unwrap();
        ui_tx
            .send(UiCmd::PushTable {
                gvr: Gvr::new("k9rs.view", "1", "pods"),
                title: "pods".into(),
            })
            .unwrap();
        ui_tx.send(tag(2, Some(1), None)).unwrap();
        ui_tx.send(detail("yaml web")).unwrap();
        root.handle_action(&Action::Render);
        (root, ui_tx, ctl_rx)
    }

    fn tag(id: ViewId, under: Option<ViewId>, replaces: Option<ViewId>) -> UiCmd {
        UiCmd::Tag {
            id,
            under,
            replaces,
        }
    }

    fn detail(title: &str) -> UiCmd {
        UiCmd::PushDetail {
            title: title.into(),
            text: "a: 1".into(),
        }
    }

    /// Esc closes the detail view before what the controller sent for it arrives.
    fn closed_detail() -> (Root, UnboundedSender<UiCmd>, UnboundedReceiver<CtlMsg>) {
        let (mut root, ui_tx, mut rx) = root_with_detail();
        root.handle_action(&Action::Key(Key::new(KeyCode::Esc)));
        assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(vec![2])]);
        (root, ui_tx, rx)
    }

    #[test]
    fn a_push_onto_a_closed_view_is_refused() {
        let (mut root, ui_tx, mut rx) = closed_detail();
        ui_tx.send(tag(3, Some(2), None)).unwrap();
        ui_tx.send(detail("describe web")).unwrap();
        root.handle_action(&Action::Render);
        assert_eq!(root.depth(), 1);
        assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(vec![3])]);
    }

    #[test]
    fn new_text_for_a_closed_view_leaves_the_one_below_alone() {
        let (mut root, ui_tx, _rx) = closed_detail();
        ui_tx
            .send(UiCmd::SetDetailText {
                view: Some(2),
                text: "a: 2".into(),
            })
            .unwrap();
        root.handle_action(&Action::Render);
        assert_eq!(root.depth(), 1);
        assert_eq!(root.title(), "pods");
    }

    #[test]
    fn a_replacement_of_a_closed_view_is_refused() {
        // What a permission change does to the view it reopens.
        let (mut root, ui_tx, mut rx) = closed_detail();
        ui_tx.send(tag(3, Some(1), Some(2))).unwrap();
        ui_tx.send(detail("yaml web")).unwrap();
        root.handle_action(&Action::Render);
        assert_eq!(root.depth(), 1);
        assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(vec![3])]);
        // And one still there is swapped.
        let (mut root, ui_tx, mut rx) = root_with_detail();
        ui_tx.send(tag(3, Some(1), Some(2))).unwrap();
        ui_tx.send(detail("yaml web-2")).unwrap();
        root.handle_action(&Action::Render);
        assert_eq!((root.depth(), root.title().as_str()), (2, "yaml web-2"));
        let sent = ctl_msgs(&mut rx);
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[test]
    fn minus_collapses_in_xray_and_goes_back_elsewhere() {
        use k9rs_resources::tree::TreeNode;
        use k9rs_tui::TreeView;
        let node = |name: &str, children| TreeNode {
            key: ObjectKey::new(Gvr::pods(), Some("ns".into()), name),
            kind: "Pod".into(),
            name: name.into(),
            status: Health::Ok,
            children,
            edge: None,
        };
        let (mut root, mut rx) = root_with_table();
        root.handle_action(&key('-'));
        assert_eq!(ctl_msgs(&mut rx), [CtlMsg::LastView]);
        let tree = crate::xray::SharedTree::new(TreeView::new(vec![node(
            "parent",
            vec![node("child", Vec::new())],
        )]));
        let (ui_tx, ui_rx) = unbounded_channel();
        root.ui_rx = ui_rx;
        ui_tx.send(UiCmd::PushTree(tree)).unwrap();
        root.handle_action(&Action::Render);
        let screen =
            |root: &mut Root| k9rs_testkit::render_to_string(80, 20, |f| root.draw(f, f.area()));
        assert!(screen(&mut root).contains("child"));
        root.handle_action(&key('-'));
        assert!(!screen(&mut root).contains("child"), "collapsed");
        let sent = ctl_msgs(&mut rx);
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[test]
    fn keys_say_which_view_they_were_pressed_in() {
        let (mut root, _ui, mut rx) = root_with_detail();
        root.handle_action(&key('m'));
        assert_eq!(
            ctl_msgs(&mut rx),
            [CtlMsg::On {
                view: 2,
                msg: Box::new(CtlMsg::ToggleManaged),
            }]
        );
    }

    #[test]
    fn q_quits_at_root_and_prompt_commands_reach_controller() {
        let (mut root, mut rx) = root_with_table();
        assert_eq!(root.handle_action(&key('q')), vec![Action::Quit]);
        root.handle_action(&key(':'));
        for c in "ctx".chars() {
            root.handle_action(&key(c));
        }
        let out = root.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        assert!(!out.iter().any(|a| matches!(a, Action::Command(_))));
        assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Command("ctx".into())]);
    }

    // ---- new keys, clipboard, terminal title, highlighting ----

    use crate::clipboard::{Clipboard, Method};
    use crate::terminal_title::TerminalTitle;
    use crate::testutil::Sink;
    use std::sync::{Arc, Mutex};

    /// Records what was copied.
    #[derive(Clone, Default)]
    struct Copies(Arc<Mutex<Vec<String>>>);
    impl Clipboard for Copies {
        fn copy(&mut self, text: &str) -> Result<Method, String> {
            self.0.lock().unwrap().push(text.to_owned());
            Ok(Method::System)
        }
    }

    fn ctl_msgs(rx: &mut UnboundedReceiver<CtlMsg>) -> Vec<CtlMsg> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|m| !matches!(m, CtlMsg::Snapshot { .. }))
            .collect()
    }

    #[test]
    fn c_copies_the_row_name_and_never_asks_the_controller() {
        let (root, mut rx) = root_with_table();
        let copies = Copies::default();
        let mut root = root.with_clipboard(Box::new(copies.clone()));
        let out = root.handle_action(&key('c'));
        assert_eq!(*copies.0.lock().unwrap(), ["web"]);
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Status(s) if s.contains("copied")))
        );
        let sent = ctl_msgs(&mut rx);
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[test]
    fn c_on_nodes_goes_to_the_controller_unless_read_only() {
        // Cordon when writable; copies like any other table in read-only mode.
        for read_only in [false, true] {
            let (ctl_tx, mut rx) = unbounded_channel();
            let (ui_tx, ui_rx) = unbounded_channel();
            let copies = Copies::default();
            let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false)
                .with_read_only(read_only)
                .with_clipboard(Box::new(copies.clone()));
            let gvr = Gvr::new("k9rs.view", "1", "nodes");
            ui_tx
                .send(UiCmd::PushTable {
                    gvr: gvr.clone(),
                    title: "nodes".into(),
                })
                .unwrap();
            root.handle_action(&Action::Render);
            root.handle_action(&Action::SetColumns(
                gvr.clone(),
                vec![ColumnSpec::text("NAME")],
            ));
            let row = Row {
                key: ObjectKey::new(gvr.clone(), None, "n1"),
                cells: vec![CellValue::Text("n1".into())],
                health: Health::Ok,
                labels: k9rs_core::Labels::default(),
            };
            root.handle_action(&Action::TableDelta(gvr, Delta::reset([row])));
            root.handle_action(&key('c'));
            let msgs = ctl_msgs(&mut rx);
            let text = copies.0.lock().unwrap().clone();
            if read_only {
                assert_eq!(text, ["n1"]);
                assert!(msgs.is_empty(), "{msgs:?}");
            } else {
                assert!(text.is_empty(), "{text:?}");
                assert!(matches!(msgs.as_slice(), [CtlMsg::Key { .. }]), "{msgs:?}");
            }
        }
    }

    #[test]
    fn copied_cluster_text_cannot_carry_controls_or_bidi() {
        let (root, _rx) = root_with_table();
        let copies = Copies::default();
        let mut root = root.with_clipboard(Box::new(copies.clone()));
        root.copy("view", "a: 1\r\nb: \u{9b}2J\u{202e}\rc");
        assert_eq!(
            *copies.0.lock().unwrap(),
            ["a: 1\nb: <U+009B>2J<U+202E><U+000D>c"]
        );
    }

    #[test]
    fn c_in_a_detail_view_copies_its_text() {
        let (ctl_tx, mut rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let copies = Copies::default();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false)
            .with_clipboard(Box::new(copies.clone()));
        ui_tx
            .send(UiCmd::PushDetail {
                title: "yaml ns/web".into(),
                text: "kind: Pod\nmetadata:\n  name: web\n".into(),
            })
            .unwrap();
        root.handle_action(&Action::Render);
        root.handle_action(&key('c'));
        assert_eq!(
            *copies.0.lock().unwrap(),
            ["kind: Pod\nmetadata:\n  name: web\n"]
        );
        // `x` / `m` are the controller's business.
        root.handle_action(&key('x'));
        root.handle_action(&key('m'));
        assert_eq!(
            ctl_msgs(&mut rx),
            [CtlMsg::ToggleDecode, CtlMsg::ToggleManaged]
        );
        // Replacing the text keeps the title and updates what `c` copies.
        ui_tx
            .send(UiCmd::SetDetailText {
                view: None,
                text: "a: 1\n".into(),
            })
            .unwrap();
        root.handle_action(&Action::Render);
        assert_eq!(root.title(), "yaml ns/web");
        root.handle_action(&key('c'));
        assert_eq!(copies.0.lock().unwrap().last().unwrap(), "a: 1\n");
        assert_eq!(root.depth(), 1);
    }

    #[test]
    fn digits_in_a_log_view_choose_the_time_window() {
        use crate::logs::{SharedLog, Window};
        use k9rs_tui::{LogView, LogViewConfig};
        let (ctl_tx, mut rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false);
        let log = SharedLog::new(LogView::new(LogViewConfig::default()));
        ui_tx
            .send(UiCmd::PushTable {
                gvr: Gvr::new("k9rs.view", "1", "pods"),
                title: "pods".into(),
            })
            .unwrap();
        ui_tx.send(UiCmd::PushLog(log)).unwrap();
        root.handle_action(&Action::Render);
        assert_eq!(root.depth(), 2);
        for c in ['0', '3', '6', '9'] {
            root.handle_action(&key(c));
        }
        assert_eq!(
            ctl_msgs(&mut rx),
            [
                CtlMsg::LogWindow(Window::Tail),
                CtlMsg::LogWindow(Window::Last(300)),
                CtlMsg::LogWindow(Window::Last(3600)),
            ]
        );
        // Esc drops the view (and with it the stream).
        root.handle_action(&Action::Key(Key::new(KeyCode::Esc)));
        assert_eq!(ctl_msgs(&mut rx), [CtlMsg::Closed(Vec::new())]);
    }

    #[test]
    fn terminal_title_follows_the_header_and_is_restored() {
        use k9rs_tui::chrome::HeaderInfo;
        let sink = Sink::default();
        let (ctl_tx, _rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), false)
            .with_terminal_title(TerminalTitle::new(Box::new(sink.clone())));
        let header = |ns: &str| HeaderInfo {
            context: "prod".into(),
            namespace: ns.into(),
            ..HeaderInfo::default()
        };
        ui_tx.send(UiCmd::Header(header("kube-system"))).unwrap();
        ui_tx.send(UiCmd::Header(header("kube-system"))).unwrap();
        ui_tx.send(UiCmd::Header(header("all"))).unwrap();
        root.handle_action(&Action::Render);
        assert_eq!(
            sink.text(),
            "\x1b[22;0t\x1b]0;k9rs: prod/kube-system\x07\x1b]0;k9rs: prod/all\x07"
        );
        drop(root);
        assert!(sink.text().ends_with("\x1b[23;0t"));
    }

    #[test]
    fn a_double_click_opens_the_row() {
        let (ctl_tx, mut rx) = unbounded_channel();
        let (ui_tx, ui_rx) = unbounded_channel();
        let mut root = Root::new(ctl_tx, ui_rx, Theme::default(), true);
        let gvr = Gvr::new("k9rs.view", "1", "pods");
        ui_tx.send(UiCmd::ResetAll).unwrap();
        ui_tx
            .send(UiCmd::PushTable {
                gvr: gvr.clone(),
                title: "pods".into(),
            })
            .unwrap();
        root.handle_action(&Action::Render);
        root.handle_action(&Action::SetColumns(
            gvr.clone(),
            vec![ColumnSpec::text("NAME")],
        ));
        let row = Row {
            key: ObjectKey::new(gvr.clone(), Some("ns".into()), "web"),
            cells: vec![CellValue::Text("web".into())],
            health: Health::Ok,
            labels: k9rs_core::Labels::default(),
        };
        root.handle_action(&Action::TableDelta(gvr, Delta::reset(vec![row])));
        let text = k9rs_testkit::render_to_string(80, 20, |f| root.draw(f, f.area()));
        let line = text.lines().position(|l| l.contains("web")).expect("row");
        let click = Action::Mouse(MouseAction::Click {
            col: 4,
            row: u16::try_from(line).unwrap(),
        });
        root.handle_action(&click);
        assert!(ctl_msgs(&mut rx).is_empty(), "one click only selects");
        root.handle_action(&click);
        assert!(ctl_msgs(&mut rx).iter().any(|m| matches!(
            m,
            CtlMsg::Select {
                intent: Intent::Drill,
                ..
            }
        )));
    }

    #[test]
    fn tab_keys_change_the_layout_and_tell_the_controller() {
        let (mut root, mut rx) = root_with_table();
        let alt = |c| {
            Action::Key(Key {
                alt: true,
                ..Key::new(KeyCode::Char(c))
            })
        };
        // One tab: `f1` is left to the view.
        root.handle_action(&Action::Key(Key::new(KeyCode::F(1))));
        assert!(matches!(ctl_msgs(&mut rx).as_slice(), [CtlMsg::Key { .. }]));
        root.handle_action(&alt('t'));
        let got = ctl_msgs(&mut rx);
        let [CtlMsg::Layout { layout, open }] = got.as_slice() else {
            panic!("{got:?}");
        };
        assert_eq!(open, &Some((layout.focused(), None)));
        let old_table =
            Action::TableDelta(Gvr::new("k9rs.view", "1", "pods"), Delta::reset(Vec::new()));
        assert!(!root.redraws(&old_table), "in the background");
        assert!(root.redraws(&Action::Render));
        // `q` at the bottom of a pane closes it, and only then quits.
        assert_ne!(root.handle_action(&key('q')), vec![Action::Quit]);
        assert!(root.redraws(&old_table));
        assert_eq!(root.handle_action(&key('q')), vec![Action::Quit]);
        // Closing the only tab quits too.
        let close = alt('w');
        assert_eq!(root.handle_action(&close), vec![Action::Quit]);
    }
}
