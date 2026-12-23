//! The output builder (cells aligned like Go's `tabwriter`, which `kubectl`
//! uses) and the value formatting shared by the describers.

use k9rs_core::{Timestamp, value::format_age};
use serde_json::Value;

pub(super) use crate::funcs::util::{NONE, arr_at, bool_at, field_str, i64_at, str_at};

/// Cell separator. Values never contain it: [`clean`] removes control chars.
const SEP: char = '\u{1}';
/// One level of indentation.
const INDENT: &str = "  ";

/// Lines of cells.
#[derive(Debug, Default)]
pub(super) struct Out {
    lines: Vec<String>,
}

impl Out {
    fn push(&mut self, level: usize, cells: &[String]) {
        let mut line = INDENT.repeat(level);
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                line.push(SEP);
            }
            line.push_str(&clean(cell));
        }
        self.lines.push(line);
    }

    /// `Key:   value`.
    pub(super) fn field(&mut self, level: usize, key: &str, value: impl AsRef<str>) {
        self.push(level, &[format!("{key}:"), value.as_ref().to_owned()]);
    }

    /// Two columns, the first taken as it is (no `:` added).
    pub(super) fn push_pair(&mut self, level: usize, key: &str, value: &str) {
        self.push(level, &[key.to_owned(), value.to_owned()]);
    }

    /// `Key:   value`, only for a non-empty value.
    pub(super) fn opt(&mut self, level: usize, key: &str, value: &str) {
        if !value.is_empty() {
            self.field(level, key, value);
        }
    }

    /// A section header (`Key:`) or any line without columns.
    pub(super) fn header(&mut self, level: usize, text: &str) {
        self.push(level, &[text.to_owned()]);
    }

    /// One value per line under the same key; `<none>` when empty.
    pub(super) fn list(&mut self, level: usize, key: &str, items: &[String]) {
        let mut items = items.iter();
        self.field(level, key, items.next().map_or(NONE, String::as_str));
        for item in items {
            self.push(level, &[String::new(), item.clone()]);
        }
    }

    /// A string map as one `key{sep}value` per line, sorted.
    pub(super) fn map(&mut self, level: usize, key: &str, map: Option<&Value>, sep: &str) {
        let items: Vec<String> = sorted(map)
            .into_iter()
            .map(|(k, v)| format!("{k}{sep}{}", scalar(v)))
            .collect();
        self.list(level, key, &items);
    }

    /// Columns under a header and a row of dashes.
    pub(super) fn table(&mut self, level: usize, headers: &[&str], rows: &[Vec<String>]) {
        let head: Vec<String> = headers.iter().map(|h| (*h).to_owned()).collect();
        let dashes: Vec<String> = headers.iter().map(|h| "-".repeat(h.len())).collect();
        self.push(level, &head);
        self.push(level, &dashes);
        for row in rows {
            self.push(level, row);
        }
    }

    /// Multi-line text kept as it is (tabs included), without alignment.
    pub(super) fn raw(&mut self, text: &str) {
        for line in text.lines() {
            self.lines
                .push(line.replace(|c: char| c.is_control() && c != '\t', " "));
        }
    }

    pub(super) fn blank(&mut self) {
        self.lines.push(String::new());
    }

    /// Align: column `i` is as wide as its widest cell within each run of
    /// consecutive lines that have a cell after it.
    pub(super) fn finish(self) -> String {
        let rows: Vec<Vec<&str>> = self.lines.iter().map(|l| l.split(SEP).collect()).collect();
        let mut widths: Vec<Vec<usize>> = rows.iter().map(|r| vec![0; r.len() - 1]).collect();
        let columns = rows.iter().map(Vec::len).max().unwrap_or(1);
        for col in 0..columns.saturating_sub(1) {
            let mut start = 0;
            while start < rows.len() {
                let end = start
                    + rows[start..]
                        .iter()
                        .take_while(|r| r.len() > col + 1)
                        .count();
                let width = rows[start..end]
                    .iter()
                    .map(|r| r[col].chars().count())
                    .max()
                    .unwrap_or(0);
                for w in &mut widths[start..end] {
                    w[col] = width + 2;
                }
                start = end + 1;
            }
        }
        let mut text = String::new();
        for (row, widths) in rows.iter().zip(widths) {
            let mut line = String::new();
            for (i, cell) in row.iter().enumerate() {
                line.push_str(cell);
                if let Some(w) = widths.get(i) {
                    let pad = w.saturating_sub(cell.chars().count());
                    line.extend(std::iter::repeat_n(' ', pad));
                }
            }
            text.push_str(line.trim_end_matches(' '));
            text.push('\n');
        }
        text
    }
}

/// One line: control characters (newlines, tabs, escapes) become spaces.
fn clean(s: &str) -> String {
    s.trim_end().replace(char::is_control, " ")
}

/// A scalar as text; objects and arrays as compact JSON.
pub(super) fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The scalar at `ptr`, `None` when absent or null.
pub(super) fn at(v: &Value, ptr: &str) -> Option<String> {
    v.pointer(ptr).filter(|v| !v.is_null()).map(scalar)
}

/// The scalar at `ptr`, or `default`.
pub(super) fn or(v: &Value, ptr: &str, default: &str) -> String {
    at(v, ptr)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

/// The entries of an object, sorted by key.
pub(super) fn sorted(map: Option<&Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = map
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .collect();
    entries.sort_by_key(|(k, _)| *k);
    entries
}

/// `a,b` of the strings of an array.
pub(super) fn joined(v: &Value, ptr: &str, sep: &str) -> String {
    arr_at(v, ptr)
        .iter()
        .map(scalar)
        .collect::<Vec<_>>()
        .join(sep)
}

/// kubectl's `True` / `False`.
pub(super) fn yes_no(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// An RFC 3339 time in kubectl's RFC 1123 form (UTC); other text unchanged.
pub(super) fn time(s: &str) -> String {
    s.parse::<Timestamp>().map_or_else(
        |_| s.to_owned(),
        |t| t.strftime("%a, %d %b %Y %H:%M:%S +0000").to_string(),
    )
}

/// The time at `ptr`, formatted, or empty.
pub(super) fn time_at(v: &Value, ptr: &str) -> String {
    time(str_at(v, ptr))
}

/// How long ago `t` was.
pub(super) fn age(now: Timestamp, t: Option<Timestamp>) -> String {
    t.map_or_else(
        || "<unknown>".to_owned(),
        |t| format_age(now.duration_since(t)),
    )
}

/// Title case with spaces for a camel-case key (`hostIP` → `Host IP`); keys
/// that are not plain identifiers are kept.
pub(super) fn label(key: &str) -> String {
    if !key.chars().all(|c| c.is_ascii_alphanumeric()) {
        return key.to_owned();
    }
    let chars: Vec<char> = key.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|p| chars.get(p));
        let lower_next = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
        let starts_word =
            prev.is_some_and(|p| c.is_ascii_uppercase() && (!p.is_ascii_uppercase() || lower_next));
        if starts_word {
            out.push(' ');
        }
        out.push(if i == 0 { c.to_ascii_uppercase() } else { c });
    }
    out
}
