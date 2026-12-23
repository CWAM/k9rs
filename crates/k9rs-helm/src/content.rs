//! Text content for the values / manifest / notes / diff / hooks views.

use std::fmt::Write as _;

use serde_json::{Map, Value};
use similar::TextDiff;

use crate::release::Release;

/// Helm-style coalesce: `user` over `defaults`. Maps merge recursively; any other
/// user value (including arrays) replaces; a user `null` deletes a default (a
/// `null` for a key without a default stays, as in Helm).
///
/// `global` and subchart tables are ordinary maps here. Helm's stored release
/// has no subchart objects (`chart.dependencies` is not serialised), so
/// `helm get values --all` has nothing else to merge: subchart defaults and
/// `global` reach it through `chart.values` and the user's values.
pub fn coalesce(defaults: &Map<String, Value>, user: &Map<String, Value>) -> Map<String, Value> {
    let mut out = defaults.clone();
    for (k, v) in user {
        match (out.get(k), v) {
            (Some(_), Value::Null) => {
                out.remove(k);
            }
            (Some(Value::Object(d)), Value::Object(u)) => {
                let merged = coalesce(d, u);
                out.insert(k.clone(), Value::Object(merged));
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// Values of a release: user-supplied (`all == false`) or computed (chart
/// defaults coalesced with user values, `all == true`; `helm get values --all`).
pub fn values(rel: &Release, all: bool) -> Map<String, Value> {
    if all {
        coalesce(&rel.chart.values, &rel.config)
    } else {
        rel.config.clone()
    }
}

/// Values rendered as YAML (`{}` when empty).
pub fn values_yaml(rel: &Release, all: bool) -> String {
    to_yaml(&Value::Object(values(rel, all)))
}

fn to_yaml(v: &Value) -> String {
    serde_saphyr::to_string(v).unwrap_or_else(|_| v.to_string())
}

/// The rendered manifest.
pub fn manifest(rel: &Release) -> &str {
    &rel.manifest
}

/// NOTES.txt.
pub fn notes(rel: &Release) -> &str {
    &rel.info.notes
}

/// All hook manifests as one multi-document YAML stream, each preceded by a
/// `# Source:` / `# Events:` comment like `helm get hooks`.
pub fn hooks(rel: &Release) -> String {
    let mut out = String::new();
    for h in &rel.hooks {
        let _ = writeln!(
            out,
            "---\n# Source: {}\n# Events: {}",
            h.path,
            h.events.join(", ")
        );
        out.push_str(h.manifest.trim_end());
        out.push('\n');
    }
    out
}

/// Unified diff of two revisions: a `## values` section (user values, YAML) then
/// a `## manifest` section. Empty sections are omitted; identical revisions give
/// an empty string.
pub fn diff(a: &Release, b: &Release) -> String {
    let (la, lb) = (format!("rev {}", a.version), format!("rev {}", b.version));
    let mut out = String::new();
    let mut section = |title: &str, x: &str, y: &str| {
        if x == y {
            return;
        }
        let d = TextDiff::from_lines(x, y)
            .unified_diff()
            .context_radius(3)
            .header(&la, &lb)
            .to_string();
        let _ = writeln!(out, "## {title}\n{d}");
    };
    section("values", &values_yaml(a, false), &values_yaml(b, false));
    section("manifest", &a.manifest, &b.manifest);
    out
}
