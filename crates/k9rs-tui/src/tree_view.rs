//! [`TreeView`]: an owner and relationship tree (xray / `kubectl tree` style)
//! drawn with box-drawing guides.
//!
//! Rows are the flattened tree, skipping collapsed subtrees. Collapse state is
//! keyed by the child-index path from the root, so it survives filtering. A
//! filter keeps every ancestor of a match visible.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use k9rs_core::{Action, Gvr, Health, KeyCode, ObjectKey};
use k9rs_filter::FilterSpec;
use k9rs_resources::tree::{EdgeKind, TreeNode};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::component::{Component, KeyHint};
use crate::input::{DoubleClick, MouseInput};
use crate::theme::Theme;

/// One flattened row, owned so drawing and key handling need no borrow of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    /// Child-index path from the root; identifies the row and its collapse state.
    path: Vec<usize>,
    /// Guides and connector, e.g. `"│  └─ "`.
    prefix: String,
    kind: String,
    key: ObjectKey,
    status: Health,
    edge: Option<EdgeKind>,
    expandable: bool,
    collapsed: bool,
}

/// The action ids RBAC refuses for the objects of one kind in one namespace.
pub type Refused = HashMap<(Gvr, Option<String>), Vec<&'static str>>;

/// `(key, label, action id, changes the cluster)` of the footer's action keys.
const ACTION_HINTS: [(&str, &str, &str, bool); 6] = [
    ("d", "describe", "describe", false),
    ("y", "yaml", "yaml", false),
    ("l", "logs", "logs", false),
    ("s", "shell", "shell", true),
    ("e", "edit", "edit", true),
    ("ctrl-d", "delete", "delete", true),
];

/// A collapsible tree of Kubernetes objects.
#[derive(Debug)]
pub struct TreeView {
    roots: Vec<TreeNode>,
    collapsed: HashSet<Vec<usize>>,
    filter: FilterSpec,
    filter_error: Option<String>,
    cursor: usize,
    offset: usize,
    theme: Theme,
    note: Option<String>,
    /// Where the rows were last drawn.
    body: Rect,
    /// Row and time of the last click, to tell a double click.
    clicked: DoubleClick,
    /// Marked objects, and the row a range is marked from.
    marks: HashSet<ObjectKey>,
    mark_anchor: Option<usize>,
    refused: Refused,
    /// Read-only mode, as the application switches it.
    read_only: Arc<AtomicBool>,
}

impl TreeView {
    /// A view over `roots`, everything expanded and the cursor on the first row.
    pub fn new(roots: Vec<TreeNode>) -> Self {
        Self {
            roots,
            collapsed: HashSet::new(),
            filter: FilterSpec::compile(""),
            filter_error: None,
            cursor: 0,
            offset: 0,
            theme: Theme::default(),
            note: None,
            body: Rect::default(),
            clicked: DoubleClick::default(),
            marks: HashSet::new(),
            mark_anchor: None,
            refused: Refused::new(),
            read_only: Arc::default(),
        }
    }

    /// Show `note` above the tree (why parts of it are missing).
    #[must_use]
    pub fn with_note(mut self, note: Option<String>) -> Self {
        self.note = note;
        self
    }

    /// Use `theme` for health colours and the selection.
    #[must_use]
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Grey the footer's mutating keys while `flag` is set.
    #[must_use]
    pub fn with_read_only(mut self, flag: Arc<AtomicBool>) -> Self {
        self.read_only = flag;
        self
    }

    /// Grey the footer keys RBAC refuses on the object under the cursor.
    pub fn set_refused(&mut self, refused: Refused) {
        self.refused = refused;
    }

    /// Replace the tree (after a refresh). Collapse state is kept by path; the
    /// cursor is clamped to the new rows.
    pub fn set_roots(&mut self, roots: Vec<TreeNode>) {
        self.roots = roots;
        self.clamp_cursor();
        self.mark_anchor = None;
        // Marks of objects that are gone would come back with a namesake.
        if !self.marks.is_empty() {
            let mut there = HashSet::new();
            let mut nodes: Vec<&TreeNode> = self.roots.iter().collect();
            while let Some(n) = nodes.pop() {
                there.insert(&n.key);
                nodes.extend(&n.children);
            }
            self.marks.retain(|k| there.contains(k));
        }
    }

    /// Marked objects that are on a visible row, in display order.
    pub fn marked(&self) -> Vec<ObjectKey> {
        let mut seen = HashSet::new();
        self.rows()
            .into_iter()
            .map(|r| r.key)
            .filter(|k| self.marks.contains(k) && seen.insert(k.clone()))
            .collect()
    }

    fn toggle_mark(&mut self) {
        if let Some(key) = self.selected() {
            if !self.marks.remove(&key) {
                self.marks.insert(key);
            }
            self.mark_anchor = Some(self.cursor);
        }
    }

    fn mark_range(&mut self) {
        let anchor = self.mark_anchor.unwrap_or(self.cursor);
        let (a, b) = (anchor.min(self.cursor), anchor.max(self.cursor));
        let range = self.rows().into_iter().skip(a).take(b + 1 - a);
        self.marks.extend(range.map(|r| r.key));
        self.mark_anchor = Some(self.cursor);
    }

    /// The object under the cursor, if any row is visible.
    pub fn selected(&self) -> Option<ObjectKey> {
        self.rows().get(self.cursor).map(|r| r.key.clone())
    }

    /// The message from the last filter that did not parse, if any.
    pub fn filter_error(&self) -> Option<&str> {
        self.filter_error.as_deref()
    }

    /// Visible rows, in display order.
    fn rows(&self) -> Vec<Row> {
        let mut out = Vec::new();
        self.walk(&self.roots, &[], "", true, &mut out);
        out
    }

    fn walk(
        &self,
        nodes: &[TreeNode],
        parent: &[usize],
        guide: &str,
        root_level: bool,
        out: &mut Vec<Row>,
    ) {
        let kept: Vec<usize> = (0..nodes.len())
            .filter(|&i| self.keeps(&nodes[i]))
            .collect();
        for (pos, &i) in kept.iter().enumerate() {
            let node = &nodes[i];
            let last = pos + 1 == kept.len();
            let mut path = parent.to_vec();
            path.push(i);
            let collapsed = self.collapsed.contains(&path);
            let connector = match (root_level, last) {
                (true, _) => "",
                (false, true) => "└─ ",
                (false, false) => "├─ ",
            };
            out.push(Row {
                path: path.clone(),
                prefix: format!("{guide}{connector}"),
                kind: node.kind.clone(),
                key: node.key.clone(),
                status: node.status,
                edge: node.edge,
                expandable: !node.children.is_empty(),
                collapsed,
            });
            if !collapsed {
                let child_guide = if root_level {
                    String::new()
                } else {
                    format!("{guide}{}", if last { "   " } else { "│  " })
                };
                self.walk(&node.children, &path, &child_guide, false, out);
            }
        }
    }

    /// Whether `node` or a descendant passes the filter.
    fn keeps(&self, node: &TreeNode) -> bool {
        if self.filter.is_empty() {
            return true;
        }
        let text = format!("{} {}", node.kind, node.key);
        self.filter.matches(&text) || node.children.iter().any(|c| self.keeps(c))
    }

    fn clamp_cursor(&mut self) {
        let len = self.rows().len();
        self.cursor = self.cursor.min(len.saturating_sub(1));
    }

    fn move_by(&mut self, delta: isize) {
        let len = self.rows().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = self.cursor.saturating_add_signed(delta).min(len - 1);
    }

    fn toggle(&mut self, expand: Option<bool>) {
        let rows = self.rows();
        let Some(row) = rows.get(self.cursor) else {
            return;
        };
        if !row.expandable {
            return;
        }
        let want_collapsed = match expand {
            Some(expand) => !expand,
            None => !row.collapsed,
        };
        if want_collapsed {
            self.collapsed.insert(row.path.clone());
        } else {
            self.collapsed.remove(&row.path);
        }
    }

    /// Left: collapse an expanded row, otherwise move to its parent.
    fn left(&mut self) {
        let rows = self.rows();
        let Some(row) = rows.get(self.cursor) else {
            return;
        };
        if row.expandable && !row.collapsed {
            self.collapsed.insert(row.path.clone());
            return;
        }
        if row.path.len() > 1 {
            let parent = &row.path[..row.path.len() - 1];
            if let Some(idx) = rows.iter().position(|r| r.path == parent) {
                self.cursor = idx;
            }
        }
    }

    fn set_filter(&mut self, text: &str) {
        match FilterSpec::parse(text) {
            Ok(spec) => {
                self.filter = spec;
                self.filter_error = None;
            }
            Err(e) => {
                self.filter = FilterSpec::compile("");
                self.filter_error = Some(e.to_string());
            }
        }
        self.cursor = 0;
        self.offset = 0;
    }

    fn row_line(&self, row: &Row, selected: bool) -> Line<'static> {
        let marker = match (row.expandable, row.collapsed) {
            (false, _) => "  ",
            (true, true) => "▸ ",
            (true, false) => "▾ ",
        };
        let tag = match row.edge {
            Some(EdgeKind::Selects) => " [selects]",
            Some(EdgeKind::References) => " [uses]",
            Some(EdgeKind::Owner) | None => "",
        };
        let mut style = self.theme.health_style(row.status);
        if self.marks.contains(&row.key) {
            style = style.patch(self.theme.marked);
        }
        if selected {
            style = style.patch(self.theme.selected);
        }
        Line::from(vec![
            Span::styled(row.prefix.clone(), Style::default()),
            Span::styled(format!("{marker}{}/{}{tag}", row.kind, row.key.name), style),
        ])
    }

    fn jump(&mut self, last: bool) {
        let len = self.rows().len();
        self.cursor = if last { len.saturating_sub(1) } else { 0 };
    }
}

impl Component for TreeView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        match action {
            Action::SetFilter(text) => {
                self.set_filter(text);
                Vec::new()
            }
            Action::Key(key) if key.ctrl && !key.alt && key.code == KeyCode::Char(' ') => {
                self.mark_range();
                Vec::new()
            }
            Action::Key(key) if key.ctrl && !key.alt && key.code == KeyCode::Char('\\') => {
                self.marks.clear();
                self.mark_anchor = None;
                Vec::new()
            }
            Action::Key(key) if !key.ctrl && !key.alt => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    self.move_by(1);
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.move_by(-1);
                    Vec::new()
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    self.jump(false);
                    Vec::new()
                }
                KeyCode::Char('G') | KeyCode::End => {
                    self.jump(true);
                    Vec::new()
                }
                KeyCode::Char(' ') => {
                    self.toggle_mark();
                    Vec::new()
                }
                KeyCode::Char('-') => {
                    self.toggle(None);
                    Vec::new()
                }
                KeyCode::Right => {
                    self.toggle(Some(true));
                    Vec::new()
                }
                KeyCode::Left => {
                    self.left();
                    Vec::new()
                }
                KeyCode::Enter => self.selected().map(Action::Select).into_iter().collect(),
                // Not the tree's: an action on the node, for the application.
                _ => vec![action.clone()],
            },
            Action::Key(_) => vec![action.clone()],
            _ => Vec::new(),
        }
    }

    fn handle_mouse(&mut self, event: &MouseInput) -> Vec<Action> {
        match *event {
            MouseInput::ScrollUp => self.move_by(-1),
            MouseInput::ScrollDown => self.move_by(1),
            MouseInput::Click { col, row } => {
                if !self.body.contains(Position::new(col, row)) {
                    return Vec::new();
                }
                let at = self.offset + usize::from(row - self.body.y);
                if at >= self.rows().len() {
                    return Vec::new();
                }
                self.cursor = at;
                if self.clicked.click(at) {
                    return self.selected().map(Action::Select).into_iter().collect();
                }
            }
        }
        vec![Action::Render]
    }

    fn draw(&mut self, frame: &mut Frame, mut area: Rect) {
        if let Some(note) = &self.note
            && area.height > 1
        {
            let line = Rect { height: 1, ..area };
            let text = Paragraph::new(note.clone()).style(self.theme.flash_info);
            frame.render_widget(text, line);
            area.y += 1;
            area.height -= 1;
        }
        self.body = area;
        let rows = self.rows();
        let height = usize::from(area.height);
        if rows.is_empty() {
            let text = if self.filter.is_empty() {
                "no related objects"
            } else {
                "no object matches the filter"
            };
            frame.render_widget(Paragraph::new(text).style(self.theme.body), area);
            return;
        }
        self.clamp_cursor();
        if self.cursor < self.offset {
            self.offset = self.cursor;
        }
        if height > 0 && self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        let lines: Vec<Line<'static>> = rows
            .iter()
            .enumerate()
            .skip(self.offset)
            .take(height)
            .map(|(i, row)| self.row_line(row, i == self.cursor))
            .collect();
        frame.render_widget(Paragraph::new(lines).style(self.theme.body), area);
    }

    fn title(&self) -> String {
        "tree".to_owned()
    }

    fn hints(&self) -> Vec<KeyHint> {
        let mut hints = vec![
            KeyHint::new("j/k", "move"),
            KeyHint::new("space", "mark"),
            KeyHint::new("-", "collapse"),
            KeyHint::new("←/→", "fold/unfold"),
            KeyHint::new("enter", "open"),
        ];
        let read_only = self.read_only.load(Ordering::Relaxed);
        let refused = self
            .selected()
            .and_then(|k| self.refused.get(&((*k.gvr).clone(), k.namespace)));
        hints.extend(ACTION_HINTS.map(|(key, label, id, mutating)| {
            let hint = KeyHint::new(key, label);
            if (mutating && read_only) || refused.is_some_and(|r| r.contains(&id)) {
                hint.denied()
            } else {
                hint
            }
        }));
        hints
    }
}

#[cfg(test)]
mod tests {
    use k9rs_core::{Action, Gvr, Health, Key, KeyCode, ObjectKey};
    use k9rs_resources::tree::{EdgeKind, TreeNode};
    use k9rs_testkit::render_to_string;

    use super::*;

    fn node(kind: &str, name: &str, edge: Option<EdgeKind>, children: Vec<TreeNode>) -> TreeNode {
        let gvr = match kind {
            "Deployment" => Gvr::deployments(),
            "ReplicaSet" => Gvr::replicasets(),
            _ => Gvr::pods(),
        };
        TreeNode {
            key: ObjectKey::new(gvr, Some("shop".to_owned()), name),
            kind: kind.to_owned(),
            name: name.to_owned(),
            status: Health::Ok,
            children,
            edge,
        }
    }

    /// `Deployment` → `ReplicaSet` → two pods, plus a Pod with a sidecar reference.
    fn sample() -> Vec<TreeNode> {
        let rs = node(
            "ReplicaSet",
            "web-7f",
            Some(EdgeKind::Owner),
            vec![
                node("Pod", "web-7f-a", Some(EdgeKind::Owner), vec![]),
                node("Pod", "web-7f-b", Some(EdgeKind::Owner), vec![]),
            ],
        );
        vec![
            node("Deployment", "web", None, vec![rs]),
            node(
                "Pod",
                "db-0",
                None,
                vec![node(
                    "Pod",
                    "db-0-sidecar",
                    Some(EdgeKind::References),
                    vec![],
                )],
            ),
        ]
    }

    fn press(view: &mut TreeView, code: KeyCode) {
        let _ = view.handle_action(&Action::Key(Key::new(code)));
    }

    fn texts(view: &TreeView) -> Vec<String> {
        view.rows()
            .iter()
            .map(|r| format!("{}{}/{}", r.prefix, r.kind, r.key.name))
            .collect()
    }

    #[test]
    fn flattens_with_box_drawing_guides() {
        let view = TreeView::new(sample());
        assert_eq!(
            texts(&view),
            [
                "Deployment/web",
                "└─ ReplicaSet/web-7f",
                "   ├─ Pod/web-7f-a",
                "   └─ Pod/web-7f-b",
                "Pod/db-0",
                "└─ Pod/db-0-sidecar",
            ]
        );
    }

    #[test]
    fn snapshot_draws_guides() {
        let mut view = TreeView::new(sample());
        let out = render_to_string(40, 7, |f| view.draw(f, f.area()));
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn minus_collapses_and_hides_children() {
        let mut view = TreeView::new(sample());
        press(&mut view, KeyCode::Char('-'));
        assert_eq!(
            texts(&view),
            ["Deployment/web", "Pod/db-0", "└─ Pod/db-0-sidecar"]
        );
        // Space again expands.
        press(&mut view, KeyCode::Char('-'));
        assert_eq!(view.rows().len(), 6);
    }

    #[test]
    fn right_expands_and_left_collapses_or_goes_to_parent() {
        let mut view = TreeView::new(sample());
        press(&mut view, KeyCode::Char('-')); // collapse Deployment
        press(&mut view, KeyCode::Right); // expand it again
        assert_eq!(view.rows().len(), 6);
        press(&mut view, KeyCode::Char('j')); // cursor on ReplicaSet
        press(&mut view, KeyCode::Char('j')); // cursor on Pod/web-7f-a
        press(&mut view, KeyCode::Left); // leaf: goes to ReplicaSet
        assert_eq!(view.selected().map(|k| k.name), Some("web-7f".to_owned()));
        press(&mut view, KeyCode::Left); // expanded: collapses ReplicaSet (its 2 pods hide)
        assert_eq!(view.rows().len(), 4);
    }

    #[test]
    fn navigation_clamps_at_both_ends() {
        let mut view = TreeView::new(sample());
        press(&mut view, KeyCode::Char('k'));
        assert_eq!(view.selected().map(|k| k.name), Some("web".to_owned()));
        press(&mut view, KeyCode::Char('G'));
        assert_eq!(
            view.selected().map(|k| k.name),
            Some("db-0-sidecar".to_owned())
        );
        press(&mut view, KeyCode::Char('j'));
        assert_eq!(
            view.selected().map(|k| k.name),
            Some("db-0-sidecar".to_owned())
        );
        press(&mut view, KeyCode::Char('g'));
        assert_eq!(view.selected().map(|k| k.name), Some("web".to_owned()));
    }

    #[test]
    fn enter_selects_the_cursor_object() {
        let mut view = TreeView::new(sample());
        press(&mut view, KeyCode::Char('j'));
        let actions = view.handle_action(&Action::Key(Key::new(KeyCode::Enter)));
        assert_eq!(
            actions,
            vec![Action::Select(ObjectKey::new(
                Gvr::replicasets(),
                Some("shop".to_owned()),
                "web-7f"
            ))]
        );
    }

    #[test]
    fn enter_on_empty_tree_emits_nothing() {
        let mut view = TreeView::new(Vec::new());
        assert!(
            view.handle_action(&Action::Key(Key::new(KeyCode::Enter)))
                .is_empty()
        );
        assert_eq!(view.selected(), None);
    }

    #[test]
    fn filter_keeps_ancestors_of_matches() {
        let mut view = TreeView::new(sample());
        let _ = view.handle_action(&Action::SetFilter("web-7f-b".to_owned()));
        assert_eq!(
            texts(&view),
            [
                "Deployment/web",
                "└─ ReplicaSet/web-7f",
                "   └─ Pod/web-7f-b"
            ]
        );
        assert_eq!(view.filter_error(), None);
    }

    #[test]
    fn invalid_filter_reports_error_and_shows_everything() {
        let mut view = TreeView::new(sample());
        let _ = view.handle_action(&Action::SetFilter("-l".to_owned()));
        assert!(view.filter_error().is_some());
        assert_eq!(view.rows().len(), 6);
    }

    #[test]
    fn snapshot_filtered_view_with_no_match() {
        let mut view = TreeView::new(sample());
        let _ = view.handle_action(&Action::SetFilter("nothing-like-this".to_owned()));
        let out = render_to_string(40, 3, |f| view.draw(f, f.area()));
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn cursor_row_gets_the_selected_style() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        // Render the ReplicaSet name cell (after "└─ ▾ ") with and without the cursor on it.
        let name_cell = |view: &mut TreeView| {
            let mut term = Terminal::new(TestBackend::new(40, 3)).expect("terminal");
            term.draw(|f| view.draw(f, f.area())).expect("draw");
            term.backend().buffer()[(5, 1)].style()
        };
        let mut view = TreeView::new(sample());
        let unselected = name_cell(&mut view);
        press(&mut view, KeyCode::Char('j'));
        let selected = name_cell(&mut view);
        assert_ne!(selected, unselected);
    }

    #[test]
    fn snapshot_selected_row_after_scroll() {
        let mut view = TreeView::new(sample());
        for _ in 0..4 {
            press(&mut view, KeyCode::Char('j'));
        }
        // Only 3 rows fit: the cursor on row 4 forces a scroll.
        let out = render_to_string(40, 3, |f| view.draw(f, f.area()));
        k9rs_testkit::insta::assert_snapshot!(out);
    }

    #[test]
    fn a_double_click_opens_the_node_and_other_keys_are_passed_on() {
        let mut v = TreeView::new(vec![node(
            "Deployment",
            "web",
            None,
            vec![node("Pod", "web-1", Some(EdgeKind::Owner), Vec::new())],
        )]);
        render_to_string(40, 5, |f| v.draw(f, f.area()));
        let click = MouseInput::Click { col: 3, row: 1 };
        assert_eq!(v.handle_mouse(&click), [Action::Render]);
        let opened = v.handle_mouse(&click);
        assert!(
            matches!(opened.as_slice(), [Action::Select(k)] if k.name == "web-1"),
            "{opened:?}"
        );
        let key = Action::Key(Key::ctrl('d'));
        assert_eq!(v.handle_action(&key), std::slice::from_ref(&key));
    }

    #[test]
    fn space_marks_nodes_and_hidden_marks_are_not_acted_on() {
        let mut view = TreeView::new(vec![node(
            "Deployment",
            "web",
            None,
            vec![
                node("Pod", "a", None, vec![]),
                node("Pod", "b", None, vec![]),
            ],
        )]);
        press(&mut view, KeyCode::Down);
        press(&mut view, KeyCode::Char(' '));
        press(&mut view, KeyCode::Down);
        press(&mut view, KeyCode::Char(' '));
        let names = |v: &TreeView| v.marked().into_iter().map(|k| k.name).collect::<Vec<_>>();
        assert_eq!(names(&view), ["a", "b"]);
        press(&mut view, KeyCode::Char(' '));
        assert_eq!(names(&view), ["a"]);
        // Collapsed under the deployment: not on screen, so not acted on.
        press(&mut view, KeyCode::Home);
        press(&mut view, KeyCode::Char('-'));
        assert!(names(&view).is_empty());
        press(&mut view, KeyCode::Char('-'));
        let mut ctrl = Key::new(KeyCode::Char('\\'));
        ctrl.ctrl = true;
        view.handle_action(&Action::Key(ctrl));
        assert!(names(&view).is_empty());
    }

    #[test]
    fn the_footer_greys_what_rbac_or_read_only_refuse_on_the_node() {
        let mut view = TreeView::new(vec![node("Pod", "a", None, vec![])]);
        let denied = |v: &TreeView| {
            v.hints()
                .into_iter()
                .filter(|h| h.denied)
                .map(|h| h.desc)
                .collect::<Vec<_>>()
        };
        assert!(denied(&view).is_empty());
        view.set_refused(Refused::from([(
            (Gvr::pods(), Some("shop".to_owned())),
            vec!["logs", "edit"],
        )]));
        assert_eq!(denied(&view), ["logs", "edit"]);
        let read_only = Arc::new(AtomicBool::new(true));
        let view = view.with_read_only(read_only);
        assert_eq!(denied(&view), ["logs", "shell", "edit", "delete"]);
    }
}
