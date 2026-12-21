//! Diff text for detail views: live vs last-applied, object vs object, and
//! unified diffs, each as plain text plus a gutter for
//! [`DetailView::with_gutter`](k9rs_tui::DetailView::with_gutter).

use k9rs_resources::diff::{self, DiffLine, LineKind, ObjectDiff};
use serde_json::Value;

/// One `(marker, line number)` per text line.
pub type Gutter = Vec<(char, String)>;

/// Keep changes and their context; runs of unchanged lines become `⋯`.
fn collapse(lines: &[DiffLine]) -> (String, Gutter) {
    let marks = diff::gutter(lines);
    let mut text = String::new();
    let mut gutter = Vec::new();
    let mut skipping = false;
    for (line, mark) in lines.iter().zip(marks) {
        if line.kind == LineKind::Same {
            if !skipping {
                text.push_str("⋯\n");
                gutter.push((' ', String::new()));
            }
            skipping = true;
            continue;
        }
        skipping = false;
        text.push_str(&line.text);
        text.push('\n');
        gutter.push(mark);
    }
    (text, gutter)
}

fn changed(lines: &[DiffLine]) -> bool {
    lines
        .iter()
        .any(|l| matches!(l.kind, LineKind::Added | LineKind::Removed))
}

/// Live object against its last-applied configuration. `None` without the
/// annotation. `api_version` / `kind` fill in type meta that watched objects
/// lack, so it does not show up as a difference.
pub fn last_applied(obj: &Value, api_version: &str, kind: &str) -> Option<(String, Gutter)> {
    let mut obj = obj.clone();
    if let Some(m) = obj.as_object_mut() {
        m.entry("apiVersion").or_insert_with(|| api_version.into());
        if !kind.is_empty() {
            m.entry("kind").or_insert_with(|| kind.into());
        }
    }
    let lines = diff::diff_live_vs_last_applied(&obj)?;
    Some(if changed(&lines) {
        collapse(&lines)
    } else {
        ("no changes since the last apply\n".to_owned(), Vec::new())
    })
}

/// Text of a comparison of two objects.
pub fn across(d: &ObjectDiff) -> (String, Gutter) {
    let head = format!("# - {}\n# + {}\n", d.old_label, d.new_label);
    let (body, marks) = if changed(&d.lines) {
        collapse(&d.lines)
    } else {
        ("no differences\n".to_owned(), vec![(' ', String::new())])
    };
    let mut gutter = vec![(' ', String::new()); 2];
    gutter.extend(marks);
    (head + &body, gutter)
}

/// Split a unified diff into text and markers (file headers are dropped).
pub fn from_unified(diff: &str) -> (String, Gutter) {
    let mut text = String::new();
    let mut gutter = Vec::new();
    let mut in_hunk = false;
    for line in diff.lines() {
        if line.starts_with("## ") || line.starts_with("@@") {
            in_hunk = line.starts_with("@@");
        } else if !in_hunk {
            continue; // `---` / `+++` headers
        }
        let (mark, body) = match line.chars().next() {
            Some(c @ ('+' | '-')) if in_hunk => (c, &line[1..]),
            Some(' ') if in_hunk => (' ', &line[1..]),
            _ => (' ', line),
        };
        text.push_str(body);
        text.push('\n');
        gutter.push((mark, String::new()));
    }
    (text, gutter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unified_diffs_lose_headers_and_keep_markers() {
        let (text, g) =
            from_unified("## values\n--- rev 1\n+++ rev 2\n@@ -1 +1 @@\n-a: 1\n+a: 2\n b: 3\n");
        assert_eq!(text, "## values\n@@ -1 +1 @@\na: 1\na: 2\nb: 3\n");
        let marks: String = g.iter().map(|(c, _)| *c).collect();
        assert_eq!(marks, "  -+ ");
    }

    #[test]
    fn last_applied_marks_drift_and_ignores_missing_type_meta() {
        let obj = json!({"metadata": {"name": "w", "annotations": {
            "kubectl.kubernetes.io/last-applied-configuration":
                r#"{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"w"},"data":{"a":"1"}}"#}},
            "data": {"a": "1", "b": "2"}});
        let (text, g) = last_applied(&obj, "v1", "ConfigMap").expect("annotated");
        let kind_changed = text
            .lines()
            .zip(&g)
            .any(|(l, (c, _))| l.starts_with("kind") && *c != ' ');
        assert!(!kind_changed, "{text}");
        assert!(g.iter().any(|(c, _)| *c == '+'), "{g:?}");
        assert_eq!(last_applied(&json!({"metadata": {}}), "v1", "X"), None);
    }
}
