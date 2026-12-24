//! Diff text for detail views: live vs last-applied, object vs object, and
//! unified diffs, each as plain text plus a gutter for
//! [`DetailView::with_gutter`](k9rs_tui::DetailView::with_gutter).

use k9rs_resources::diff::{self, DiffLine, IgnoreList, LineKind, ObjectDiff};
use k9rs_resources::owners::field_owners;
use serde_json::Value;

/// One `(marker, line number)` per text line.
pub type Gutter = Vec<(char, String)>;

/// Longest manager name shown in the owner gutter.
const OWNER_WIDTH: usize = 20;

/// The gutter of each line: marker and line number, preceded by the field
/// manager that owns the line when there is a `manifest` to read them from.
/// Lines only in the old side have no owner.
fn labelled(lines: &[DiffLine], manifest: Option<&Value>) -> Gutter {
    let marks = diff::gutter(lines);
    let Some(obj) = manifest else {
        return marks;
    };
    let live = lines.iter().filter(|l| l.new_no.is_some());
    let mut owners = field_owners(live.map(|l| l.text.as_str()), obj).into_iter();
    let owners: Vec<String> = lines
        .iter()
        .map(|l| {
            let owner = l.new_no.and_then(|_| owners.next()).unwrap_or_default();
            owner.chars().take(OWNER_WIDTH).collect()
        })
        .collect();
    let width = owners.iter().map(|o| o.chars().count()).max().unwrap_or(0);
    let digits = marks.iter().map(|(_, n)| n.len()).max().unwrap_or(0);
    marks
        .into_iter()
        .zip(owners)
        .map(|((mark, no), owner)| (mark, format!("{owner:<width$} {no:>digits$}")))
        .collect()
}

/// Keep changes and their context; runs of unchanged lines become `⋯`.
fn collapse(lines: &[DiffLine], marks: Gutter) -> (String, Gutter) {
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

/// Every line, under a `header` comment.
fn whole(header: &str, lines: &[DiffLine], marks: Gutter) -> (String, Gutter) {
    let mut text = format!("# {header}\n");
    for line in lines {
        text.push_str(&line.text);
        text.push('\n');
    }
    let mut gutter = vec![(' ', String::new())];
    gutter.extend(marks);
    (text, gutter)
}

fn changed(lines: &[DiffLine]) -> bool {
    lines
        .iter()
        .any(|l| matches!(l.kind, LineKind::Added | LineKind::Removed))
}

/// Fill in the `apiVersion` and `kind` that listed and watched objects may
/// lack, so that their absence does not show up as a difference.
pub fn fill_type_meta(obj: &mut Value, api_version: &str, kind: &str) {
    if let Some(m) = obj.as_object_mut() {
        m.entry("apiVersion").or_insert_with(|| api_version.into());
        if !kind.is_empty() {
            m.entry("kind").or_insert_with(|| kind.into());
        }
    }
}

/// Live object against its last-applied configuration, with the field manager
/// of every line when `owners` and the object has `managedFields`. Without the
/// annotation the live object is shown with its owners; `None` if it has
/// neither. `api_version` / `kind` fill in type meta that watched objects lack,
/// so it does not show up as a difference.
pub fn last_applied(
    obj: &Value,
    api_version: &str,
    kind: &str,
    owners: bool,
) -> Option<(String, Gutter)> {
    let mut obj = obj.clone();
    fill_type_meta(&mut obj, api_version, kind);
    let managed = obj
        .pointer("/metadata/managedFields")
        .and_then(Value::as_array)
        .is_some_and(|m| !m.is_empty());
    let manifest = (owners && managed).then_some(&obj);
    let Some(lines) = diff::diff_live_vs_last_applied(&obj) else {
        if !managed {
            return None;
        }
        let mut live = obj.clone();
        IgnoreList::default().apply(&mut live);
        let lines = diff::diff_values(&live, &live);
        let marks = labelled(&lines, manifest);
        let header = "no last-applied-configuration annotation; field owners from managedFields";
        return Some(whole(header, &lines, marks));
    };
    let marks = labelled(&lines, manifest);
    Some(if changed(&lines) {
        collapse(&lines, marks)
    } else if manifest.is_some() {
        whole("no changes since the last apply", &lines, marks)
    } else {
        ("no changes since the last apply\n".to_owned(), Vec::new())
    })
}

/// Text of a comparison of two objects.
pub fn across(d: &ObjectDiff) -> (String, Gutter) {
    let head = format!("# - {}\n# + {}\n", d.old_label, d.new_label);
    let (body, marks) = if changed(&d.lines) {
        collapse(&d.lines, diff::gutter(&d.lines))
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
        let (text, g) = last_applied(&obj, "v1", "ConfigMap", true).expect("annotated");
        let kind_changed = text
            .lines()
            .zip(&g)
            .any(|(l, (c, _))| l.starts_with("kind") && *c != ' ');
        assert!(!kind_changed, "{text}");
        assert!(g.iter().any(|(c, _)| *c == '+'), "{g:?}");
        assert_eq!(
            last_applied(&json!({"metadata": {}}), "v1", "X", true),
            None
        );
    }

    #[test]
    fn owners_label_the_live_lines_and_can_be_hidden() {
        let obj = json!({"metadata": {"name": "w", "managedFields": [
            {"manager": "kubectl", "fieldsV1": {"f:data": {"f:a": {}}}}]},
            "data": {"a": "1"}});
        let shown = |owners| {
            let (text, g) = last_applied(&obj, "v1", "ConfigMap", owners).expect("managed");
            text.lines()
                .zip(g)
                .map(|(l, (_, label))| format!("{label}|{l}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(
            shown(true)
                .lines()
                .any(|l| l.starts_with("kubectl") && l.contains("a:"))
        );
        assert!(!shown(false).contains("kubectl"));
    }
}
