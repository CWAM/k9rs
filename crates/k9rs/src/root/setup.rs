//! Building a [`Root`], taking over changed settings and reading it back.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use k9rs_config::Env;
use k9rs_tui::chrome::ChromeOptions;
use k9rs_tui::{Component, DetailView, Keymap, Shell, Theme};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::ui_cmd::Prepared;
use super::views::{Kind, PaneViews};
use super::{Root, Wake};
use crate::actions;
use crate::clipboard::Clipboard;
use crate::hotkeys::Hotkeys;
use crate::keys::Keys;
use crate::msg::{CtlMsg, UiCmd};
use crate::prefs::Prefs;
use crate::terminal_title::TerminalTitle;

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

    pub(super) fn set_prefs(&mut self, prefs: Prefs) {
        // Unchanged settings keep what `ctrl-e` and `ctrl-g` toggled.
        if prefs.chrome != self.chrome {
            self.shell.set_options(prefs.chrome);
        }
        self.shell.header.art.clone_from(&prefs.logo);
        self.chrome = prefs.chrome;
        self.prefs = prefs;
        self.sync_full_screen();
    }

    pub(super) fn sync_full_screen(&mut self) {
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
    pub(super) fn set_keys(&mut self, keys: Arc<Keys>) {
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

    pub(super) fn set_theme(&mut self, theme: Theme) {
        self.shell.set_theme(theme.clone());
        self.theme = theme;
    }
}
