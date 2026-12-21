//! Diffs between objects: live versus `kubectl apply`'s last-applied
//! configuration, and two objects from different namespaces or contexts.
//!
//! Both sides are rendered as YAML (keys sorted, because `serde_json::Value`
//! keeps them sorted) and compared line by line with `similar`. Fields that are
//! server-owned or noisy are removed first by an [`IgnoreList`] of JSON
//! pointers, which is configurable.
//!
//! The gutter follows bat: `+` for added lines, `-` for removed lines and `~`
//! for both kinds of line inside a block that replaced text.

use serde_json::Value;

/// Annotation that `kubectl apply` writes with the last applied manifest.
pub const LAST_APPLIED_ANNOTATION: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// Unchanged lines within this distance of a change are [`LineKind::Context`];
/// further away they are [`LineKind::Same`].
pub const CONTEXT_LINES: usize = 3;

/// JSON pointers removed from both sides by [`IgnoreList::default`].
pub const DEFAULT_IGNORE: &[&str] = &[
    "/metadata/managedFields",
    "/metadata/resourceVersion",
    "/metadata/uid",
    "/metadata/creationTimestamp",
    "/metadata/generation",
    "/metadata/selfLink",
    "/metadata/annotations/kubectl.kubernetes.io~1last-applied-configuration",
    "/status",
];

/// JSON pointers (RFC 6901) to delete before comparing.
///
/// A pointer whose parent is missing is ignored, so one list works for every
/// kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoreList {
    /// The pointers to remove.
    pub pointers: Vec<String>,
}

impl Default for IgnoreList {
    fn default() -> Self {
        Self {
            pointers: DEFAULT_IGNORE.iter().map(|p| (*p).to_owned()).collect(),
        }
    }
}

impl IgnoreList {
    /// Ignore nothing.
    pub fn none() -> Self {
        Self {
            pointers: Vec::new(),
        }
    }

    /// This list plus one more pointer.
    #[must_use]
    pub fn with(mut self, pointer: impl Into<String>) -> Self {
        self.pointers.push(pointer.into());
        self
    }

    /// Remove every listed pointer from `value`.
    pub fn apply(&self, value: &mut Value) {
        for pointer in &self.pointers {
            remove_pointer(value, pointer);
        }
    }
}

/// Remove the object member at `pointer` (RFC 6901). Array elements are not
/// addressed. A parent object that the removal leaves empty is removed too, so
/// deleting the last annotation does not leave `annotations: {}` behind.
fn remove_pointer(value: &mut Value, pointer: &str) {
    let Some(rest) = pointer.strip_prefix('/') else {
        return;
    };
    let segments: Vec<String> = rest
        .split('/')
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect();
    remove_path(value, &segments);
}

fn remove_path(value: &mut Value, segments: &[String]) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    match segments {
        [] => {}
        [last] => {
            map.remove(last);
        }
        [first, rest @ ..] => {
            let Some(child) = map.get_mut(first) else {
                return;
            };
            remove_path(child, rest);
            if child.as_object().is_some_and(serde_json::Map::is_empty) {
                map.remove(first);
            }
        }
    }
}

/// The object `kubectl apply` last recorded, parsed from its annotation.
///
/// `None` when the annotation is missing or is not valid JSON.
pub fn last_applied(obj: &Value) -> Option<Value> {
    let raw = obj
        .pointer("/metadata/annotations")?
        .get(LAST_APPLIED_ANNOTATION)?
        .as_str()?;
    serde_json::from_str(raw).ok()
}

/// What a [`DiffLine`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// Unchanged, far from any change.
    Same,
    /// Only in the new side.
    Added,
    /// Only in the old side.
    Removed,
    /// Unchanged, within [`CONTEXT_LINES`] of a change.
    Context,
}

/// One line of a diff, with its 1-based line numbers on each side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    /// What kind of line this is.
    pub kind: LineKind,
    /// Line number in the old side, if the line exists there.
    pub old_no: Option<usize>,
    /// Line number in the new side, if the line exists there.
    pub new_no: Option<usize>,
    /// The line's text, without its newline.
    pub text: String,
}

/// A diff between two objects that have labels (`ctx/ns`, `ctx`, …).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDiff {
    /// Label of the old side.
    pub old_label: String,
    /// Label of the new side.
    pub new_label: String,
    /// The full diff, changes and nearby context.
    pub lines: Vec<DiffLine>,
}

/// Diff of the live object against its last-applied configuration, using the
/// default [`IgnoreList`]. Old side is the last-applied manifest, new side is
/// the live object. `None` when there is no last-applied annotation.
pub fn diff_live_vs_last_applied(obj: &Value) -> Option<Vec<DiffLine>> {
    diff_live_vs_last_applied_with(obj, &IgnoreList::default())
}

/// As [`diff_live_vs_last_applied`], with a caller-supplied ignore list.
pub fn diff_live_vs_last_applied_with(obj: &Value, ignore: &IgnoreList) -> Option<Vec<DiffLine>> {
    let mut old = last_applied(obj)?;
    let mut new = obj.clone();
    ignore.apply(&mut old);
    ignore.apply(&mut new);
    Some(diff_values(&old, &new))
}

/// Diff two objects from different namespaces or contexts. Both sides use the
/// default [`IgnoreList`] plus `/metadata/namespace`, so the namespace itself is
/// not reported as a change.
pub fn diff_objects_across(
    old_label: &str,
    old: &Value,
    new_label: &str,
    new: &Value,
) -> ObjectDiff {
    let ignore = IgnoreList::default().with("/metadata/namespace");
    let (mut old, mut new) = (old.clone(), new.clone());
    ignore.apply(&mut old);
    ignore.apply(&mut new);
    ObjectDiff {
        old_label: old_label.to_owned(),
        new_label: new_label.to_owned(),
        lines: diff_values(&old, &new),
    }
}

/// Line diff of two values rendered as YAML. Old side is `old`, new side is `new`.
pub fn diff_values(old: &Value, new: &Value) -> Vec<DiffLine> {
    diff_text(&to_yaml(old), &to_yaml(new))
}

fn to_yaml(v: &Value) -> String {
    serde_saphyr::to_string(v).unwrap_or_else(|_| v.to_string())
}

fn diff_text(old: &str, new: &str) -> Vec<DiffLine> {
    let diff = similar::TextDiff::from_lines(old, new);
    let raw: Vec<(similar::ChangeTag, Option<usize>, Option<usize>, String)> = diff
        .iter_all_changes()
        .map(|c| {
            (
                c.tag(),
                c.old_index().map(|i| i + 1),
                c.new_index().map(|i| i + 1),
                c.value().trim_end_matches(['\n', '\r']).to_owned(),
            )
        })
        .collect();
    let changed: Vec<bool> = raw
        .iter()
        .map(|(tag, ..)| *tag != similar::ChangeTag::Equal)
        .collect();
    raw.into_iter()
        .enumerate()
        .map(|(i, (tag, old_no, new_no, text))| {
            let kind = match tag {
                similar::ChangeTag::Delete => LineKind::Removed,
                similar::ChangeTag::Insert => LineKind::Added,
                similar::ChangeTag::Equal if near_change(&changed, i) => LineKind::Context,
                similar::ChangeTag::Equal => LineKind::Same,
            };
            DiffLine {
                kind,
                old_no,
                new_no,
                text,
            }
        })
        .collect()
}

fn near_change(changed: &[bool], i: usize) -> bool {
    let lo = i.saturating_sub(CONTEXT_LINES);
    let hi = (i + CONTEXT_LINES + 1).min(changed.len());
    changed[lo..hi].iter().any(|&c| c)
}

/// Gutter markers and line numbers for `lines`, one entry per line.
///
/// The marker is `+` for an added line, `-` for a removed line, and `~` for any
/// added or removed line in a run that has both (a replaced block). Unchanged lines get
/// a space. The number is the new-side line number, or the old-side one for a removed line;
/// it is empty when the line has none.
pub fn gutter(lines: &[DiffLine]) -> Vec<(char, String)> {
    let mut markers = vec![' '; lines.len()];
    let mut start = 0;
    while start < lines.len() {
        if !is_change(lines[start].kind) {
            start += 1;
            continue;
        }
        let end = lines[start..]
            .iter()
            .position(|l| !is_change(l.kind))
            .map_or(lines.len(), |p| start + p);
        let run = &lines[start..end];
        let mixed = run.iter().any(|l| l.kind == LineKind::Added)
            && run.iter().any(|l| l.kind == LineKind::Removed);
        for (offset, line) in run.iter().enumerate() {
            markers[start + offset] = match line.kind {
                _ if mixed => '~',
                LineKind::Added => '+',
                LineKind::Removed => '-',
                LineKind::Same | LineKind::Context => ' ',
            };
        }
        start = end;
    }
    lines
        .iter()
        .zip(markers)
        .map(|(line, marker)| {
            let no = match line.kind {
                LineKind::Removed => line.old_no,
                _ => line.new_no,
            };
            (marker, no.map_or_else(String::new, |n| n.to_string()))
        })
        .collect()
}

fn is_change(kind: LineKind) -> bool {
    matches!(kind, LineKind::Added | LineKind::Removed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn deployment(replicas: u64, applied: Option<Value>) -> Value {
        let mut annotations = serde_json::Map::new();
        if let Some(applied) = applied {
            annotations.insert(
                LAST_APPLIED_ANNOTATION.to_owned(),
                Value::String(applied.to_string()),
            );
        }
        json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {
                "name": "web",
                "namespace": "shop",
                "uid": "u-1",
                "resourceVersion": "42",
                "generation": 3,
                "creationTimestamp": "2026-01-01T00:00:00Z",
                "managedFields": [{"manager": "kubectl"}],
                "annotations": annotations,
            },
            "spec": {"replicas": replicas, "template": {"spec": {"image": "web:1"}}},
            "status": {"readyReplicas": replicas},
        })
    }

    fn applied_spec(replicas: u64) -> Value {
        json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop"},
            "spec": {"replicas": replicas, "template": {"spec": {"image": "web:1"}}},
        })
    }

    fn texts(lines: &[DiffLine], kind: LineKind) -> Vec<&str> {
        lines
            .iter()
            .filter(|l| l.kind == kind)
            .map(|l| l.text.as_str())
            .collect()
    }

    #[test]
    fn last_applied_parses_annotation() {
        let obj = deployment(2, Some(applied_spec(2)));
        assert_eq!(last_applied(&obj), Some(applied_spec(2)));
    }

    #[test]
    fn last_applied_absent_or_invalid_is_none() {
        assert_eq!(last_applied(&deployment(2, None)), None);
        let mut bad = deployment(2, None);
        bad["metadata"]["annotations"] = json!({LAST_APPLIED_ANNOTATION: "{not json"});
        assert_eq!(last_applied(&bad), None);
    }

    #[test]
    fn no_diff_without_last_applied() {
        assert!(diff_live_vs_last_applied(&deployment(2, None)).is_none());
    }

    #[test]
    fn identical_live_and_applied_has_no_changes() {
        // The live object carries server fields, which the default ignore list drops.
        let lines = diff_live_vs_last_applied(&deployment(2, Some(applied_spec(2))))
            .expect("annotation present");
        assert!(lines.iter().all(|l| l.kind == LineKind::Same));
    }

    #[test]
    fn live_drift_shows_added_and_removed_lines() {
        let lines = diff_live_vs_last_applied(&deployment(5, Some(applied_spec(2))))
            .expect("annotation present");
        assert_eq!(texts(&lines, LineKind::Removed), ["  replicas: 2"]);
        assert_eq!(texts(&lines, LineKind::Added), ["  replicas: 5"]);
    }

    #[test]
    fn ignore_list_is_configurable() {
        let obj = deployment(2, Some(applied_spec(2)));
        // Without the defaults, server-owned fields show up as changes.
        let lines = diff_live_vs_last_applied_with(&obj, &IgnoreList::none()).expect("annotation");
        assert!(
            texts(&lines, LineKind::Added)
                .iter()
                .any(|t| t.contains("uid"))
        );
        assert!(
            texts(&lines, LineKind::Added)
                .iter()
                .any(|t| t.contains("status"))
        );
    }

    #[test]
    fn ignore_pointer_with_escaped_key_is_removed() {
        let mut v = json!({"metadata": {"annotations": {"a/b": "1", "keep": "2"}}});
        IgnoreList::none()
            .with("/metadata/annotations/a~1b")
            .apply(&mut v);
        assert_eq!(v, json!({"metadata": {"annotations": {"keep": "2"}}}));
    }

    #[test]
    fn ignore_pointer_with_missing_parent_is_a_noop() {
        let mut v = json!({"spec": {}});
        IgnoreList::none().with("/metadata/uid").apply(&mut v);
        assert_eq!(v, json!({"spec": {}}));
    }

    #[test]
    fn diff_values_line_numbers_are_one_based() {
        let lines = diff_values(&json!({"a": 1}), &json!({"a": 2}));
        let removed = lines
            .iter()
            .find(|l| l.kind == LineKind::Removed)
            .expect("removed line");
        assert_eq!((removed.old_no, removed.new_no), (Some(1), None));
        let added = lines
            .iter()
            .find(|l| l.kind == LineKind::Added)
            .expect("added line");
        assert_eq!((added.old_no, added.new_no), (None, Some(1)));
    }

    #[test]
    fn far_unchanged_lines_are_same_and_near_ones_are_context() {
        // YAML is "a: 1" .. "g: 1" (indices 0..=6), then the changed "h" line at 7.
        let old = json!({"a": 1, "b": 1, "c": 1, "d": 1, "e": 1, "f": 1, "g": 1, "h": 1});
        let mut new = old.clone();
        new["h"] = json!(2);
        let lines = diff_values(&old, &new);
        assert_eq!(lines[0].kind, LineKind::Same);
        assert_eq!(lines[3].kind, LineKind::Same);
        assert_eq!(lines[4].kind, LineKind::Context);
        assert_eq!(lines[6].kind, LineKind::Context);
        assert_eq!(lines[7].kind, LineKind::Removed);
    }

    #[test]
    fn ignore_removal_prunes_parents_it_empties() {
        let mut v = json!({"metadata": {"annotations": {"only": "one"}}, "spec": {}});
        IgnoreList::none()
            .with("/metadata/annotations/only")
            .apply(&mut v);
        // `spec: {}` was already empty and is not on the removal path, so it stays.
        assert_eq!(v, json!({"spec": {}}));
    }

    #[test]
    fn gutter_marks_pure_additions_and_removals() {
        let lines = [
            DiffLine {
                kind: LineKind::Same,
                old_no: Some(1),
                new_no: Some(1),
                text: "a".into(),
            },
            DiffLine {
                kind: LineKind::Added,
                old_no: None,
                new_no: Some(2),
                text: "b".into(),
            },
            DiffLine {
                kind: LineKind::Removed,
                old_no: Some(2),
                new_no: None,
                text: "c".into(),
            },
        ];
        // The removed line follows the added one, so this run is mixed.
        let g = gutter(&lines);
        assert_eq!(
            g,
            vec![
                (' ', "1".to_owned()),
                ('~', "2".to_owned()),
                ('~', "2".to_owned())
            ]
        );
        let pure_add = gutter(&lines[1..2]);
        assert_eq!(pure_add, vec![('+', "2".to_owned())]);
        let pure_del = gutter(&lines[2..3]);
        assert_eq!(pure_del, vec![('-', "2".to_owned())]);
    }

    #[test]
    fn cross_object_diff_ignores_namespace_and_reports_labels() {
        let a = json!({"metadata": {"name": "web", "namespace": "shop"}, "spec": {"replicas": 1}});
        let b =
            json!({"metadata": {"name": "web", "namespace": "shop-eu"}, "spec": {"replicas": 3}});
        let d = diff_objects_across("prod/shop", &a, "eu/shop-eu", &b);
        assert_eq!(d.old_label, "prod/shop");
        assert_eq!(d.new_label, "eu/shop-eu");
        assert!(!d.lines.iter().any(|l| l.text.contains("namespace")));
        assert_eq!(texts(&d.lines, LineKind::Removed), ["  replicas: 1"]);
        assert_eq!(texts(&d.lines, LineKind::Added), ["  replicas: 3"]);
    }

    #[test]
    fn snapshot_cross_object_diff_with_gutter() {
        let a = json!({
            "metadata": {"name": "web", "namespace": "prod", "labels": {"app": "web"}},
            "spec": {"replicas": 3, "strategy": {"type": "RollingUpdate"}},
        });
        let b = json!({
            "metadata": {"name": "web", "namespace": "staging", "labels": {"app": "web"}},
            "spec": {"replicas": 1, "strategy": {"type": "RollingUpdate"}, "paused": true},
        });
        let d = diff_objects_across("prod/web", &a, "staging/web", &b);
        let marks = gutter(&d.lines);
        let out: Vec<String> = d
            .lines
            .iter()
            .zip(marks)
            .map(|(line, (marker, no))| format!("{marker} {no:>3} {}", line.text))
            .collect();
        insta::assert_snapshot!(out.join("\n"));
    }
}
