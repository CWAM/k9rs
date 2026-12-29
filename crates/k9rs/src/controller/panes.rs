//! Tabs and split panes, as the controller sees them. The fields of the
//! controller that belong to a pane are those of the focused one; the others
//! are parked here. [`UiCmd::Target`] tells the UI which pane follows.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use k9rs_config::state::{SavedPane, SavedTab};
use k9rs_core::{Action, Scope};
use k9rs_tui::chrome::Rbac;
use k9rs_tui::layout::{Layout, TabShape};
use k9rs_tui::{PaneId, Split};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::{AppController, ViewKind, ViewState};
use crate::command::NsArg;
use crate::drill::RowFilter;
use crate::history::{History, Target};
use crate::msg::UiCmd;
use crate::multi::Namespaces;
use crate::nsstate;

/// How a [`SavedTab`] spells [`Split::Stacked`].
const STACKED: &str = "stacked";

/// What the controller keeps per pane.
pub(super) struct PaneState {
    pub(super) views: Vec<ViewState>,
    pub(super) namespace: Scope,
    pub(super) multi: Vec<String>,
    histories: HashMap<String, History>,
}

/// The panes that do not have the focus, and what is saved of all of them.
#[derive(Default)]
pub(super) struct Panes {
    /// The pane the controller's own view fields are about.
    current: PaneId,
    parked: HashMap<PaneId, PaneState>,
    layout: Layout,
    /// Is the pane on screen? Read by the tasks of its views.
    shown: HashMap<PaneId, Arc<AtomicBool>>,
    /// What was last read from or written to the state file.
    saved: Option<(String, Vec<SavedTab>, usize)>,
}

/// What it takes to open the pane's view again: the topmost view that a
/// command can name.
fn spec(views: &[ViewState], active: &Namespaces) -> SavedPane {
    let found = views.iter().rev().find_map(|v| {
        let loc = v.loc.as_ref()?;
        let view = match &loc.target {
            Target::Table {
                gvr,
                rows: RowFilter::None,
                containers_of: None,
            } => gvr.to_string(),
            Target::Mixed { title, .. } => title.clone(),
            Target::Command(c) => c.clone(),
            _ => return None,
        };
        let namespace = match &loc.scope {
            Namespaces::One(Scope::Cluster) => active.label(),
            scope => scope.label(),
        };
        Some(SavedPane {
            view,
            namespace,
            filter: loc.filter.clone(),
        })
    });
    found.unwrap_or_else(|| SavedPane {
        view: "pods".into(),
        namespace: active.label(),
        filter: String::new(),
    })
}

fn active_of(state: &PaneState) -> Namespaces {
    if state.multi.is_empty() {
        state.namespace.clone().into()
    } else {
        Namespaces::Many(state.multi.clone())
    }
}

impl AppController {
    fn swap_pane(&mut self, state: &mut PaneState) {
        std::mem::swap(&mut self.views, &mut state.views);
        std::mem::swap(&mut self.namespace, &mut state.namespace);
        std::mem::swap(&mut self.multi, &mut state.multi);
        std::mem::swap(&mut self.histories, &mut state.histories);
    }

    /// An empty pane in the namespace of the current one.
    fn blank_pane(&self) -> PaneState {
        PaneState {
            views: Vec::new(),
            namespace: self.namespace.clone(),
            multi: self.multi.clone(),
            histories: HashMap::new(),
        }
    }

    /// Make `id` the pane that messages and view commands are about.
    pub(super) fn switch_pane(&mut self, id: PaneId) -> bool {
        if id == self.panes.current {
            return true;
        }
        self.flush_replacing();
        let Some(mut state) = self.panes.parked.remove(&id) else {
            return false;
        };
        self.swap_pane(&mut state);
        let old = std::mem::replace(&mut self.panes.current, id);
        self.panes.parked.insert(old, state);
        self.ui(UiCmd::Target(id));
        true
    }

    pub(super) fn current_pane(&self) -> PaneId {
        self.panes.current
    }

    /// Every pane but the current one.
    pub(super) fn other_panes(&self) -> Vec<PaneId> {
        self.panes.parked.keys().copied().collect()
    }

    /// The other panes that are on screen.
    pub(super) fn visible_panes(&self) -> Vec<PaneId> {
        self.panes.layout.visible().to_vec()
    }

    fn mark_shown(&mut self) {
        let layout = &self.panes.layout;
        self.panes.shown.retain(|id, _| layout.contains(*id));
        for (id, shown) in &self.panes.shown {
            shown.store(layout.visible().contains(id), Ordering::Relaxed);
        }
    }

    /// A sender for a task of the current pane's views: its redraw requests
    /// are dropped while the pane is in a background tab.
    pub(super) fn task_actions(&mut self) -> UnboundedSender<Action> {
        let shown = self
            .panes
            .shown
            .entry(self.panes.current)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)))
            .clone();
        let (tx, mut rx) = unbounded_channel();
        let out = self.actions.clone();
        tokio::spawn(async move {
            while let Some(a) = rx.recv().await {
                if a == Action::Render && !shown.load(Ordering::Relaxed) {
                    continue;
                }
                if out.send(a).is_err() {
                    break;
                }
            }
        });
        tx
    }

    /// The header and RBAC badge of the pane that now has the focus.
    pub(super) fn focus_header(&mut self) {
        self.send_header(Rbac::Unknown);
        let top = self.views.last();
        if let Some(gvr) = top
            .filter(|v| matches!(v.kind, ViewKind::Table) && v.opened.is_some())
            .map(|v| v.gvr.clone())
            && let Some(listed) = self.top_listed()
        {
            self.check_rbac(&gvr, &listed);
        }
    }

    /// The UI changed its tabs or panes.
    pub(super) fn apply_layout(&mut self, layout: Layout, open: Option<(PaneId, Option<String>)>) {
        if let Some((id, then)) = open {
            let origin = self.views.iter().rev().find_map(|v| v.loc.clone());
            let pane = self.blank_pane();
            self.panes.parked.insert(id, pane);
            self.panes.layout = layout;
            self.switch_pane(id);
            self.mark_shown();
            match then {
                Some(line) => self.command(&line),
                None => {
                    if let Some(loc) = origin {
                        self.go(loc);
                    }
                }
            }
            // A command may have rearranged the panes meanwhile. What is still
            // being read is seen to when it arrives.
            if self.views.is_empty() && !self.opening() {
                self.open_fallback();
            }
        } else {
            let focus = layout.focused();
            self.panes.layout = layout;
            self.switch_pane(focus);
        }
        self.forget_closed();
        self.mark_shown();
        self.focus_header();
    }

    /// Nothing the pane asked for is still on its way: see to what waited for
    /// that.
    pub(super) fn opened(&mut self) {
        // What was to be opened could not be: a pane is not left empty.
        if self.views.is_empty() && self.live.is_some() {
            self.open_fallback();
        }
        let pane = self.current_pane();
        if let Some((_, line)) = self.typed_next.take_if(|(p, _)| *p == pane) {
            self.command(&line);
        }
    }

    fn open_fallback(&mut self) {
        if self.live.is_some() {
            self.command("pods");
        } else {
            self.push_contexts();
        }
    }

    /// Drop the views (and so the watches) of closed panes.
    fn forget_closed(&mut self) {
        let layout = &self.panes.layout;
        let current = self.panes.current;
        let closed: Vec<PaneId> = self
            .panes
            .parked
            .keys()
            .copied()
            .filter(|id| !layout.contains(*id) && *id != current)
            .collect();
        for id in closed {
            for v in self
                .panes
                .parked
                .remove(&id)
                .into_iter()
                .flat_map(|p| p.views)
            {
                self.filters.remove(&v.view_gvr);
                self.restrictions.remove(&v.view_gvr);
            }
        }
    }

    /// What the panes without the focus show, to open it again elsewhere.
    pub(super) fn other_specs(&self) -> Vec<(PaneId, SavedPane)> {
        let parked = self.panes.parked.iter();
        parked
            .map(|(id, p)| (*id, spec(&p.views, &active_of(p))))
            .collect()
    }

    /// Before a context switch: close the views of the other panes.
    pub(super) fn drop_other_views(&mut self) {
        let home = self.current_pane();
        for id in self.other_panes() {
            self.switch_pane(id);
            self.reset_views();
        }
        self.switch_pane(home);
    }

    /// The connection failed: nothing is left to show in other panes.
    pub(super) fn collapse_panes(&mut self) {
        self.panes.parked.clear();
        self.panes.layout.keep_only(self.panes.current);
        self.mark_shown();
        self.ui(UiCmd::SetLayout(self.panes.layout.clone()));
    }

    /// Open `spec` in the current pane.
    fn open_spec(&mut self, spec: &SavedPane, with_namespace: bool) {
        if with_namespace && !spec.namespace.is_empty() {
            self.set_active(NsArg::parse(&spec.namespace).into());
        }
        if !spec.filter.is_empty() {
            self.restore = Some((spec.filter.clone(), None));
        }
        self.command(&spec.view);
        self.restore = None;
        if self.views.is_empty() && !self.opening() {
            self.open_fallback();
        }
    }

    /// After a context switch: the other panes show the same kinds, in the
    /// namespace of the new context.
    pub(super) fn reopen_others(&mut self, specs: Vec<(PaneId, SavedPane)>) {
        let home = self.current_pane();
        for (id, spec) in specs {
            if let Some(p) = self.panes.parked.get_mut(&id) {
                p.namespace = self.namespace.clone();
                p.multi.clone_from(&self.multi);
            }
            if self.switch_pane(id) {
                self.open_spec(&spec, false);
            }
        }
        self.switch_pane(home);
        self.focus_header();
    }

    /// Open the tabs remembered for the context (`k9rs.restore_tabs`);
    /// `false` when there are none.
    pub(super) fn restore_tabs(&mut self) -> bool {
        if !self.cfg.restore_tabs {
            return false;
        }
        let (Some(path), Some(live)) = (&self.cfg.state_path, &self.live) else {
            return false;
        };
        let (tabs, active) = nsstate::load_tabs(path, &live.cluster, &live.context);
        if tabs.is_empty() {
            return false;
        }
        let key = self.state_key(&live.cluster, &live.context);
        self.panes.saved = Some((key, tabs.clone(), active));
        let shapes: Vec<TabShape> = tabs
            .iter()
            .map(|t| TabShape {
                panes: t.panes.len(),
                focus: t.focus,
                split: if t.split == STACKED {
                    Split::Stacked
                } else {
                    Split::SideBySide
                },
            })
            .collect();
        self.panes.layout.restore(&shapes, active);
        let layout = self.panes.layout.clone();
        let focus = layout.focused();
        self.views.clear();
        self.panes.parked.clear();
        self.panes.current = focus;
        for id in layout.panes().filter(|id| *id != focus) {
            let pane = self.blank_pane();
            self.panes.parked.insert(id, pane);
        }
        self.mark_shown();
        self.ui(UiCmd::SetLayout(layout.clone()));
        self.ui(UiCmd::Target(focus));
        let mut specs: Vec<(PaneId, SavedPane)> = layout
            .tabs()
            .iter()
            .zip(tabs)
            .flat_map(|(t, saved)| t.panes().iter().copied().zip(saved.panes))
            .collect();
        // The focused pane last: its header stays.
        specs.sort_by_key(|(id, _)| *id == focus);
        // `-n` and `-A` win over what was saved.
        let with_namespace = self.cfg.namespace.is_none();
        for (id, spec) in specs {
            if self.switch_pane(id) {
                self.open_spec(&spec, with_namespace);
            }
        }
        self.switch_pane(focus);
        self.focus_header();
        true
    }

    /// Remember the tabs, when they changed (`k9rs.restore_tabs`).
    pub(super) fn save_tabs(&mut self) {
        // A pane still being opened would be saved as what it is not.
        if !self.cfg.restore_tabs || self.any_opening() {
            return;
        }
        let (Some(path), Some(live)) = (&self.cfg.state_path, &self.live) else {
            return;
        };
        let key = self.state_key(&live.cluster, &live.context);
        let layout = &self.panes.layout;
        let pane = |id: &PaneId| {
            if *id == self.panes.current {
                Some(spec(&self.views, &self.active()))
            } else {
                let p = self.panes.parked.get(id)?;
                Some(spec(&p.views, &active_of(p)))
            }
        };
        let tabs: Vec<SavedTab> = if layout.has_several_panes() {
            let tabs = layout.tabs().iter();
            tabs.map(|t| SavedTab {
                split: match t.split() {
                    Split::Stacked => STACKED.into(),
                    Split::SideBySide => String::new(),
                },
                focus: t.focus_index(),
                panes: t.panes().iter().filter_map(pane).collect(),
            })
            .collect()
        } else {
            Vec::new()
        };
        let active = if tabs.is_empty() { 0 } else { layout.active() };
        let now = (key, tabs, active);
        match &self.panes.saved {
            Some(before) if *before == now => return,
            Some(before) if before.0 == now.0 => {}
            // Never wipe what an earlier run saved just because this one has
            // no tabs (`-c`, say).
            _ if now.1.is_empty() => return,
            _ => {}
        }
        if let Err(e) = nsstate::save_tabs(path, &live.cluster, &live.context, &now.1, now.2) {
            tracing::warn!(error = %e, "cannot persist the tabs");
        }
        self.panes.saved = Some(now);
    }
}
