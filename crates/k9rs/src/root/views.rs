//! The views of each pane: their bookkeeping, pushing, popping and replacing.

use std::sync::Arc;

use k9rs_core::Gvr;
use k9rs_tui::syntax::{Language, SyntaxHighlighter};
use k9rs_tui::{Component, DetailFeed, DetailView, KeyHint, PaneId};

use super::Root;
use crate::actions::Override;
use crate::diff_view::Gutter;
use crate::keys::Scope;
#[cfg(doc)]
use crate::msg::UiCmd;
use crate::msg::{CtlMsg, ViewId};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Table,
    Detail,
    Log,
    Tree,
    /// Pulses and capacity: they bind their own keys.
    Panel,
}

impl Kind {
    pub(super) fn scope(self) -> Scope {
        match self {
            Self::Table => Scope::Table,
            Self::Detail => Scope::Detail,
            Self::Log => Scope::Logs,
            Self::Tree => Scope::Xray,
            Self::Panel => Scope::Panels,
        }
    }
}

/// Per-view bookkeeping parallel to the shell's view stack.
pub(super) struct ViewMeta {
    pub(super) kind: Kind,
    /// The controller's name for the view; `None` for views it does not know
    /// (the placeholder, plugin output).
    pub(super) id: Option<ViewId>,
    /// The unique view GVR of a table (hints are addressed by it).
    pub(super) gvr: Option<Gvr>,
    pub(super) hints: Vec<KeyHint>,
    /// Crumb title of a detail view (kept when its text is replaced).
    pub(super) title: String,
    /// Text of a detail view (what `c` copies).
    pub(super) text: Option<String>,
    /// Live detail views: where later content (and what to copy) comes from.
    pub(super) feed: Option<DetailFeed>,
    /// Keys taken over by `override: true` plugins.
    pub(super) overrides: Vec<Override>,
    /// Saved filters of a table's kind.
    pub(super) saved: Vec<String>,
}

impl ViewMeta {
    pub(super) fn new(kind: Kind) -> Self {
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
pub(super) struct PaneViews {
    pub(super) views: Vec<ViewMeta>,
    /// Only the placeholder: the first real view replaces it, so the depth
    /// matches the controller's view list.
    pub(super) fresh: bool,
    /// The identity announced for the next push ([`UiCmd::Tag`]).
    pub(super) tag: Option<Tag>,
    /// The last push was refused: what follows it is not for the top view.
    pub(super) refused: bool,
}

/// See [`UiCmd::Tag`].
pub(super) struct Tag {
    pub(super) id: ViewId,
    pub(super) under: Option<ViewId>,
    pub(super) replaces: Option<ViewId>,
}

impl PaneViews {
    /// The identity of the topmost view that has one.
    pub(super) fn identified(&self) -> Option<ViewId> {
        self.views.iter().rev().find_map(|v| v.id)
    }
}

impl PaneViews {
    pub(super) fn placeholder() -> Self {
        Self {
            views: vec![ViewMeta::new(Kind::Detail)],
            fresh: true,
            tag: None,
            refused: false,
        }
    }
}

impl Root {
    pub(super) fn focused(&self) -> PaneId {
        self.shell.layout().focused()
    }

    pub(super) fn focused_pane(&self) -> Option<&PaneViews> {
        self.panes.get(&self.focused())
    }

    /// The view with the keys.
    pub(super) fn top(&self) -> Option<&ViewMeta> {
        self.focused_pane()?.views.last()
    }

    pub(super) fn top_mut(&mut self, pane: PaneId) -> Option<&mut ViewMeta> {
        self.panes.get_mut(&pane)?.views.last_mut()
    }

    /// The view of any pane whose table listens on `gvr`.
    pub(super) fn view_mut(&mut self, gvr: &Gvr) -> Option<&mut ViewMeta> {
        self.panes
            .values_mut()
            .flat_map(|p| &mut p.views)
            .find(|m| m.gvr.as_ref() == Some(gvr))
    }

    /// The top view's GVR (rows of mixed views need it to name their kind).
    pub(super) fn top_gvr(&self) -> Option<&Gvr> {
        self.top().and_then(|v| v.gvr.as_ref())
    }

    pub(super) fn placeholder_view(&self) -> Box<dyn Component> {
        Box::new(
            DetailView::new("k9rs", "Connecting…\n\nq quits", self.detail_map.clone())
                .with_theme(self.theme.clone()),
        )
    }

    pub(super) fn push(&mut self, mut meta: ViewMeta, view: Box<dyn Component>) {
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
    pub(super) fn pop_view(&mut self, pane: PaneId, id: ViewId) {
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

    pub(super) fn detail_view(&self, title: &str, text: &str) -> DetailView {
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
    pub(super) fn replace_detail(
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

    pub(super) fn sync_depth(&mut self) {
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

    pub(super) fn sync_hints(&mut self) {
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
}
