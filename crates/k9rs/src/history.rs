//! Back/forward history of the places the user has been, one [`History`] per
//! context. Pure data: the controller decides what a [`Location`] reopens.

use k9rs_core::Gvr;
use k9rs_helm::{ReleaseId, ReleaseMeta};

use crate::command::DiffCmd;
use crate::drill::RowFilter;
use crate::multi::Namespaces;

/// Entries kept per context.
pub const CAP: usize = 50;

/// What a location shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// One kind.
    Table {
        /// The resource (the containers pseudo-resource's pod GVR for containers).
        gvr: Gvr,
        /// Client-side restriction (label selector, node, owner).
        rows: RowFilter,
        /// Containers of this pod (`namespace`, `name`).
        containers_of: Option<(String, String)>,
    },
    /// Several kinds in one table.
    Mixed {
        /// View title (`pods,svc` or a view name).
        title: String,
        /// The kinds.
        kinds: Vec<Gvr>,
    },
    /// A view of one object.
    Object {
        /// Its resource.
        gvr: Gvr,
        /// Its namespace (`None`: cluster-scoped).
        namespace: Option<String>,
        /// Its name.
        name: String,
        /// How it is shown.
        view: ObjectView,
    },
    /// The revisions of one Helm release.
    HelmHistory(ReleaseId),
    /// A page of one Helm release revision.
    HelmPage {
        /// The revision shown.
        meta: ReleaseMeta,
        /// Which page.
        page: HelmPage,
    },
    /// `:diff` of two objects, with both sides spelled out.
    Diff(DiffCmd),
    /// A view reopened by running its command again (contexts, helm, xray, …).
    Command(String),
}

/// How [`Target::Object`] shows its object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectView {
    /// YAML, optionally with secret values decoded.
    Yaml {
        /// Show decoded `data` of a secret.
        decoded: bool,
    },
    /// The description.
    Describe,
    /// Its logs.
    Logs {
        /// One container, else all of them.
        container: Option<String>,
        /// Of the previous instance.
        previous: bool,
    },
}

/// Which page of a Helm release [`Target::HelmPage`] shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelmPage {
    /// The values.
    Values,
    /// The rendered manifest.
    Manifest,
    /// The notes.
    Notes,
    /// What changed since an earlier revision.
    Diff {
        /// The revision compared with.
        old: ReleaseMeta,
        /// Keep comparing the latest revision (else the one shown).
        latest: bool,
    },
}

/// One visited place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// What is shown.
    pub target: Target,
    /// The namespaces the view lists.
    pub scope: Namespaces,
    /// The active namespace selection at the time.
    pub active: Namespaces,
    /// `/` filter text.
    pub filter: String,
    /// Selected row (`namespace`, `name`).
    pub selected: Option<(Option<String>, String)>,
}

impl Location {
    /// The same kind(s) in the same namespaces (filter and cursor aside).
    pub fn same_place(&self, other: &Self) -> bool {
        self.target == other.target && self.scope == other.scope
    }

    /// One-line description, e.g. `pods(kube-system)`.
    pub fn title(&self) -> String {
        let scope = |name: &str| match &self.scope {
            Namespaces::One(k9rs_core::Scope::Cluster) => name.to_owned(),
            s => format!("{name}({})", s.label()),
        };
        match &self.target {
            Target::Table {
                containers_of: Some((_, pod)),
                ..
            } => format!("containers({pod})"),
            Target::Table { gvr, .. } => scope(&gvr.resource),
            Target::Mixed { title, .. } => scope(title),
            Target::Command(c) => format!(":{c}"),
            Target::Object {
                namespace,
                name,
                view,
                ..
            } => {
                let at = namespace
                    .as_ref()
                    .map_or_else(|| name.clone(), |ns| format!("{ns}/{name}"));
                let what = match view {
                    ObjectView::Yaml { decoded: false } => "yaml",
                    ObjectView::Yaml { decoded: true } => "decoded",
                    ObjectView::Describe => "describe",
                    ObjectView::Logs {
                        previous: false, ..
                    } => "logs",
                    ObjectView::Logs { previous: true, .. } => "previous-logs",
                };
                match view {
                    ObjectView::Logs {
                        container: Some(c), ..
                    } => format!("{what}({at}:{c})"),
                    _ => format!("{what}({at})"),
                }
            }
            Target::HelmHistory(id) => format!("history({})", id.name),
            Target::HelmPage { meta, page } => {
                let what = match page {
                    HelmPage::Values => "values",
                    HelmPage::Manifest => "manifest",
                    HelmPage::Notes => "notes",
                    HelmPage::Diff { .. } => "diff",
                };
                format!("helm-{what}({}:{})", meta.id.name, meta.revision)
            }
            Target::Diff(cmd) => format!("diff({}/{})", cmd.resource, cmd.name),
        }
    }
}

/// A browser-like list of locations with a current position.
#[derive(Debug, Clone, Default)]
pub struct History {
    entries: Vec<Location>,
    pos: usize,
    /// The place shown before the current one (`-`, like `cd -`).
    previous: Option<Location>,
}

impl History {
    /// Visit `loc`: forward entries are dropped. Visiting the current place
    /// again keeps its filter and selection.
    pub fn record(&mut self, loc: Location) {
        if let Some(cur) = self.entries.get_mut(self.pos)
            && cur.same_place(&loc)
        {
            cur.active = loc.active;
            return;
        }
        self.previous = self.current().cloned();
        if !self.entries.is_empty() {
            self.entries.truncate(self.pos + 1);
        }
        self.entries.push(loc);
        if self.entries.len() > CAP {
            self.entries.remove(0);
        }
        self.pos = self.entries.len() - 1;
    }

    /// The user closed the view on top and `loc` is showing again: step back if
    /// that is where the history came from, else record it.
    pub fn returned(&mut self, loc: Location) {
        match self.pos.checked_sub(1).and_then(|i| self.entries.get(i)) {
            Some(prev) if prev.same_place(&loc) => {
                self.previous = self.current().cloned();
                self.pos -= 1;
            }
            _ => self.record(loc),
        }
    }

    /// Remember the filter and cursor of the current entry, if it is `place`.
    pub fn update(&mut self, place: &Location) {
        if let Some(cur) = self.entries.get_mut(self.pos)
            && cur.same_place(place)
        {
            cur.filter.clone_from(&place.filter);
            cur.selected.clone_from(&place.selected);
        }
    }

    /// Move to entry `index` (oldest first) and return it.
    pub fn jump(&mut self, index: usize) -> Option<Location> {
        let loc = self.entries.get(index)?.clone();
        if index != self.pos {
            self.previous = self.current().cloned();
        }
        self.pos = index;
        Some(loc)
    }

    /// Move to a place picked from a list made earlier. The entry is looked
    /// up again, so a history that changed since then still leads there; a
    /// place that left the list is recorded anew.
    pub fn revisit(&mut self, place: Location) -> Location {
        let entries = &self.entries;
        let found = entries
            .iter()
            .position(|l| *l == place)
            .or_else(|| entries.iter().rposition(|l| l.same_place(&place)));
        if let Some(loc) = found.and_then(|i| self.jump(i)) {
            return loc;
        }
        self.record(place.clone());
        place
    }

    /// One step back.
    pub fn back(&mut self) -> Option<Location> {
        self.jump(self.pos.checked_sub(1)?)
    }

    /// One step forward.
    pub fn forward(&mut self) -> Option<Location> {
        self.jump(self.pos + 1)
    }

    /// Switch to the place shown before this one. Calling it again comes back.
    /// When that place left the list, it is returned for the caller to record.
    pub fn last(&mut self) -> Option<Location> {
        let previous = self.previous.clone()?;
        match self.entries.iter().rposition(|l| l.same_place(&previous)) {
            Some(i) => self.jump(i),
            None => Some(previous),
        }
    }

    /// The current entry.
    pub fn current(&self) -> Option<&Location> {
        self.entries.get(self.pos)
    }

    /// Index of the current entry.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// All entries, oldest first.
    pub fn entries(&self) -> &[Location] {
        &self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_core::Scope;

    fn loc(resource: &str) -> Location {
        Location {
            target: Target::Table {
                gvr: Gvr::core("v1", resource),
                rows: RowFilter::None,
                containers_of: None,
            },
            scope: Scope::AllNamespaces.into(),
            active: Scope::AllNamespaces.into(),
            filter: String::new(),
            selected: None,
        }
    }

    fn titles(h: &History) -> Vec<String> {
        h.entries().iter().map(Location::title).collect()
    }

    #[test]
    fn back_forward_and_truncation() {
        let mut h = History::default();
        assert!(h.back().is_none());
        for r in ["a", "b", "c"] {
            h.record(loc(r));
        }
        assert_eq!(h.back(), Some(loc("b")));
        assert_eq!(h.back(), Some(loc("a")));
        assert!(h.back().is_none());
        assert_eq!(h.forward(), Some(loc("b")));
        h.record(loc("d"));
        assert_eq!(titles(&h), ["a(all)", "b(all)", "d(all)"]);
        assert!(h.forward().is_none());
    }

    #[test]
    fn a_picked_place_is_found_after_the_list_changed() {
        let mut h = History::default();
        for r in ["a", "b", "c"] {
            h.record(loc(r));
        }
        let listed = h.entries()[1].clone();
        // `b` leaves the list and its index now holds something else.
        h.jump(0);
        h.record(loc("d"));
        assert_eq!(h.revisit(listed), loc("b"));
        assert_eq!(h.current(), Some(&loc("b")));
        assert_eq!(h.revisit(loc("a")), loc("a"));
        assert_eq!(h.position(), 0);
    }

    #[test]
    fn last_switches_between_two_places() {
        let mut h = History::default();
        assert!(h.last().is_none());
        for r in ["a", "b", "c"] {
            h.record(loc(r));
        }
        assert_eq!(h.last(), Some(loc("b")));
        assert_eq!(h.last(), Some(loc("c")));
        h.jump(0);
        assert_eq!(h.last(), Some(loc("c")));
        // A place that was truncated away is still returned.
        h.jump(0);
        h.record(loc("d"));
        h.back();
        assert_eq!(h.last(), Some(loc("d")));
    }

    #[test]
    fn same_place_keeps_filter_and_returned_steps_back() {
        let mut h = History::default();
        h.record(loc("a"));
        let mut seen = loc("a");
        seen.filter = "web".into();
        h.update(&seen);
        h.record(loc("a"));
        assert_eq!(h.current().map(|l| l.filter.as_str()), Some("web"));
        h.record(loc("b"));
        h.returned(loc("a"));
        assert_eq!(h.position(), 0);
        assert_eq!(h.entries().len(), 2);
    }

    #[test]
    fn capped() {
        let mut h = History::default();
        for i in 0..CAP + 10 {
            h.record(loc(&format!("r{i}")));
        }
        assert_eq!(h.entries().len(), CAP);
        assert_eq!(h.position(), CAP - 1);
        assert_eq!(h.entries()[0].title(), "r10(all)");
    }
}
