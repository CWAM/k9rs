//! Tabs and split panes as pure data: which panes exist, how they are
//! arranged and which one has the focus. The [`Shell`](crate::Shell) keeps the
//! views of each pane; the application keeps whatever else belongs to one.

/// Names a pane for as long as it exists; never reused.
pub type PaneId = u64;

/// Most panes a tab can be split into.
pub const MAX_PANES: usize = 4;

/// How the panes of a tab are arranged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Split {
    /// Next to each other (a vertical divider).
    #[default]
    SideBySide,
    /// One above the other (a horizontal divider).
    Stacked,
}

/// A request to change the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutOp {
    /// Open a tab after the active one and go to it.
    NewTab,
    /// Close the active tab and all its panes.
    CloseTab,
    /// Go to the tab on the right (wraps).
    NextTab,
    /// Go to the tab on the left (wraps).
    PrevTab,
    /// Go to tab number `n`, counting from 1.
    GoTab(usize),
    /// Split the active tab and focus the new pane.
    Split(Split),
    /// Close the focused pane; its tab too, if it was the only one.
    ClosePane,
    /// Focus the next pane of the tab (wraps).
    FocusNext,
}

/// One tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    panes: Vec<PaneId>,
    focus: usize,
    split: Split,
}

impl Tab {
    /// Its panes, left to right or top to bottom.
    pub fn panes(&self) -> &[PaneId] {
        &self.panes
    }

    /// The pane that gets the keys while the tab is active.
    pub fn focused(&self) -> PaneId {
        self.panes[self.focus]
    }

    /// Index of [`Self::focused`] in [`Self::panes`].
    pub fn focus_index(&self) -> usize {
        self.focus
    }

    /// How the panes are arranged.
    pub fn split(&self) -> Split {
        self.split
    }
}

/// The shape of a tab to build with [`Layout::restore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabShape {
    /// Number of panes.
    pub panes: usize,
    /// Index of the focused one.
    pub focus: usize,
    /// Arrangement.
    pub split: Split,
}

/// All tabs. There is always at least one tab with one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    tabs: Vec<Tab>,
    active: usize,
    next: PaneId,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            tabs: vec![Tab {
                panes: vec![0],
                focus: 0,
                split: Split::default(),
            }],
            active: 0,
            next: 1,
        }
    }
}

impl Layout {
    /// The tabs, left to right.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Index of the active tab.
    pub fn active(&self) -> usize {
        self.active
    }

    /// The active tab.
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// The pane that gets the keys.
    pub fn focused(&self) -> PaneId {
        self.tab().focused()
    }

    /// The panes on screen.
    pub fn visible(&self) -> &[PaneId] {
        self.tab().panes()
    }

    /// Every pane of every tab.
    pub fn panes(&self) -> impl Iterator<Item = PaneId> + '_ {
        self.tabs.iter().flat_map(|t| t.panes.iter().copied())
    }

    /// Does the pane exist?
    pub fn contains(&self, pane: PaneId) -> bool {
        self.panes().any(|p| p == pane)
    }

    /// More than one pane in all.
    pub fn has_several_panes(&self) -> bool {
        self.panes().nth(1).is_some()
    }

    fn fresh(&mut self) -> PaneId {
        let id = self.next;
        self.next += 1;
        id
    }

    /// Carry out `op`. `false` when there is nothing to do: the tab does not
    /// exist, the tab is full, or the last pane would be closed.
    pub fn apply(&mut self, op: LayoutOp) -> bool {
        let before = (self.tabs.clone(), self.active);
        let tabs = self.tabs.len();
        match op {
            LayoutOp::NewTab => {
                let pane = self.fresh();
                self.active += 1;
                self.tabs.insert(
                    self.active,
                    Tab {
                        panes: vec![pane],
                        focus: 0,
                        split: Split::default(),
                    },
                );
            }
            LayoutOp::CloseTab => self.close_tab(),
            LayoutOp::NextTab => self.active = (self.active + 1) % tabs,
            LayoutOp::PrevTab => self.active = (self.active + tabs - 1) % tabs,
            LayoutOp::GoTab(n) => {
                if (1..=tabs).contains(&n) {
                    self.active = n - 1;
                }
            }
            LayoutOp::Split(split) => {
                if self.tab().panes.len() < MAX_PANES {
                    let pane = self.fresh();
                    let tab = &mut self.tabs[self.active];
                    tab.split = split;
                    tab.focus += 1;
                    tab.panes.insert(tab.focus, pane);
                }
            }
            LayoutOp::ClosePane => {
                let tab = &mut self.tabs[self.active];
                if tab.panes.len() > 1 {
                    tab.panes.remove(tab.focus);
                    tab.focus = tab.focus.saturating_sub(1);
                } else {
                    self.close_tab();
                }
            }
            LayoutOp::FocusNext => {
                let tab = &mut self.tabs[self.active];
                tab.focus = (tab.focus + 1) % tab.panes.len();
            }
        }
        before != (self.tabs.clone(), self.active)
    }

    fn close_tab(&mut self) {
        if self.tabs.len() > 1 {
            self.tabs.remove(self.active);
            self.active = self.active.saturating_sub(1);
        }
    }

    /// Focus `pane` if it is on screen; `true` when the focus moved.
    pub fn focus(&mut self, pane: PaneId) -> bool {
        let tab = &mut self.tabs[self.active];
        match tab.panes.iter().position(|p| *p == pane) {
            Some(i) if i != tab.focus => {
                tab.focus = i;
                true
            }
            _ => false,
        }
    }

    /// Close everything but `pane`.
    pub fn keep_only(&mut self, pane: PaneId) {
        if self.contains(pane) {
            self.tabs = vec![Tab {
                panes: vec![pane],
                focus: 0,
                split: Split::default(),
            }];
            self.active = 0;
        }
    }

    /// Replace everything by tabs of these shapes, all with new panes. Shapes
    /// are clamped to what is possible; no shapes leave one new pane.
    pub fn restore(&mut self, shapes: &[TabShape], active: usize) {
        let one = [TabShape {
            panes: 1,
            focus: 0,
            split: Split::default(),
        }];
        let shapes = if shapes.is_empty() { &one } else { shapes };
        self.tabs = shapes
            .iter()
            .map(|s| {
                let panes: Vec<PaneId> = (0..s.panes.clamp(1, MAX_PANES))
                    .map(|_| self.fresh())
                    .collect();
                Tab {
                    focus: s.focus.min(panes.len() - 1),
                    panes,
                    split: s.split,
                }
            })
            .collect();
        self.active = active.min(self.tabs.len() - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(l: &Layout) -> (Vec<Vec<PaneId>>, usize, PaneId) {
        let tabs = l.tabs().iter().map(|t| t.panes().to_vec()).collect();
        (tabs, l.active(), l.focused())
    }

    #[test]
    fn tabs_open_cycle_and_close() {
        let mut l = Layout::default();
        assert!(!l.apply(LayoutOp::CloseTab), "the last tab stays");
        assert!(!l.apply(LayoutOp::ClosePane));
        assert!(!l.apply(LayoutOp::NextTab));
        assert!(l.apply(LayoutOp::NewTab));
        assert!(l.apply(LayoutOp::NewTab));
        assert_eq!(shape(&l), (vec![vec![0], vec![1], vec![2]], 2, 2));
        assert!(l.apply(LayoutOp::NextTab));
        assert_eq!(l.focused(), 0);
        assert!(l.apply(LayoutOp::PrevTab));
        assert_eq!(l.focused(), 2);
        assert!(l.apply(LayoutOp::GoTab(2)));
        assert!(!l.apply(LayoutOp::GoTab(9)));
        assert!(!l.apply(LayoutOp::GoTab(0)));
        assert!(l.apply(LayoutOp::CloseTab));
        assert_eq!(shape(&l), (vec![vec![0], vec![2]], 0, 0));
    }

    #[test]
    fn panes_split_focus_and_close() {
        let mut l = Layout::default();
        assert!(l.apply(LayoutOp::Split(Split::Stacked)));
        assert_eq!((l.visible(), l.focused()), (&[0, 1][..], 1));
        assert_eq!(l.tab().split(), Split::Stacked);
        assert!(l.apply(LayoutOp::FocusNext));
        assert_eq!(l.focused(), 0);
        assert!(l.focus(1));
        assert!(!l.focus(1));
        assert!(!l.focus(77));
        assert!(l.apply(LayoutOp::ClosePane));
        assert_eq!(shape(&l), (vec![vec![0]], 0, 0));
        for _ in 1..MAX_PANES {
            assert!(l.apply(LayoutOp::Split(Split::SideBySide)));
        }
        assert!(!l.apply(LayoutOp::Split(Split::SideBySide)), "full");
    }

    #[test]
    fn closing_the_only_pane_of_a_tab_closes_the_tab() {
        let mut l = Layout::default();
        l.apply(LayoutOp::NewTab);
        assert!(l.apply(LayoutOp::ClosePane));
        assert_eq!(shape(&l), (vec![vec![0]], 0, 0));
        assert!(!l.has_several_panes());
    }

    #[test]
    fn restore_and_keep_only_never_reuse_ids() {
        let mut l = Layout::default();
        l.restore(
            &[
                TabShape {
                    panes: 2,
                    focus: 9,
                    split: Split::Stacked,
                },
                TabShape {
                    panes: 0,
                    focus: 0,
                    split: Split::SideBySide,
                },
            ],
            7,
        );
        assert_eq!(shape(&l), (vec![vec![1, 2], vec![3]], 1, 3));
        l.apply(LayoutOp::PrevTab);
        assert_eq!(l.focused(), 2);
        l.keep_only(3);
        assert_eq!(shape(&l), (vec![vec![3]], 0, 3));
        l.restore(&[], 0);
        assert_eq!(l.focused(), 4);
    }
}
