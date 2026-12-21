//! JSON log records for [`LogView`](crate::log_view::LogView).
//!
//! Kube-free and UI-light: this module detects JSON records, splits them into
//! the fields a log reader cares about, styles them for the pretty view, and
//! compiles the level and field filters.
//!
//! # Detection
//!
//! A line is a JSON record when, after leading whitespace, it starts with `{`
//! and parses as a JSON object. The `{` test runs first, so ordinary text lines
//! cost one byte comparison. Every other line is plain text and always stays
//! raw.
//!
//! # Pretty rendering (`J` toggles)
//!
//! A record renders as `<time> <LEVEL> <msg> key=value…`:
//!
//! * time: the first of `time`, `ts`, `timestamp`, `@timestamp` (string or number);
//! * level: the first of `level`, `lvl`, `severity`, `log.level` that names a
//!   level (`trace` … `fatal`, or a pino-style number 10…60);
//! * message: the first of `msg`, `message`, `log` that is a string;
//! * everything else: `key=value`, sorted by key. Values with spaces or empty
//!   values are quoted; nested values are shown as compact JSON.
//!
//! Dotted names such as `log.level` also reach into nested objects. A field
//! that is used for time, level or message is not repeated in the `key=value`
//! tail.
//!
//! # Level filter (`L` cycles)
//!
//! `all` → `warn+` → `error+`. Lines without a recognised level always pass,
//! because a plain-text line (or a stack trace continuation) cannot be
//! classified and dropping it would hide data.
//!
//! # Query grammar (`/`, JSON mode only)
//!
//! The query is split on whitespace. A term of the form `name=value` or
//! `name~pattern` is a *field clause*; `name` is letters, digits, `_`, `-`,
//! `.` or `@`. Every other term is joined back together and matched as the
//! *text clause* with the normal `k9rs-filter` rules (smart case, `!` to invert).
//!
//! * `level=error` — the field equals `error`, compared case-insensitively.
//! * `req.method=GET` — dotted paths reach nested fields.
//! * `msg~timeout|refused` — the field matches the regex (smart case, via
//!   `k9rs-filter`).
//! * `level=error db` — two clauses, both must hold: the level is `error` and
//!   the raw line contains `db`.
//!
//! All field clauses must hold. A field clause never matches a line that is not
//! a JSON record, and a missing field never matches. Field clauses only apply in
//! JSON mode (`J` on); with `J` off, the query is plain text as before.

use k9rs_filter::FilterSpec;
use ratatui::style::{Modifier, Style};
use serde_json::{Map, Value};

use crate::theme::Theme;

/// A parsed JSON object record.
pub type JsonObject = Map<String, Value>;

/// Field names read as the record time, in priority order.
pub const TIME_KEYS: &[&str] = &["time", "ts", "timestamp", "@timestamp"];
/// Field names read as the level, in priority order.
pub const LEVEL_KEYS: &[&str] = &["level", "lvl", "severity", "log.level"];
/// Field names read as the message, in priority order.
pub const MSG_KEYS: &[&str] = &["msg", "message", "log"];

/// Parse `text` as a JSON object record. Returns `None` for anything else.
pub fn detect(text: &str) -> Option<JsonObject> {
    let t = text.trim_start();
    if !t.starts_with('{') {
        return None;
    }
    match serde_json::from_str::<Value>(t) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

/// A log severity, ordered from least to most severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// `trace`.
    Trace,
    /// `debug`.
    Debug,
    /// `info`.
    Info,
    /// `warn` / `warning`.
    Warn,
    /// `error` / `err`.
    Error,
    /// `fatal` / `critical` / `panic`.
    Fatal,
}

impl Level {
    /// Parse a level name (case-insensitive) such as `WARN` or `err`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "trace" | "trc" => Some(Self::Trace),
            "debug" | "dbg" => Some(Self::Debug),
            "info" | "information" | "inf" => Some(Self::Info),
            "warn" | "warning" | "wrn" => Some(Self::Warn),
            "error" | "err" => Some(Self::Error),
            "fatal" | "critical" | "crit" | "panic" => Some(Self::Fatal),
            _ => None,
        }
    }

    /// Level from a JSON value: a name, or a pino/bunyan numeric level.
    fn from_value(v: &Value) -> Option<Self> {
        match v {
            Value::String(s) => Self::parse(s),
            Value::Number(n) => match n.as_u64()? {
                10 => Some(Self::Trace),
                20 => Some(Self::Debug),
                30 => Some(Self::Info),
                40 => Some(Self::Warn),
                50 => Some(Self::Error),
                60 => Some(Self::Fatal),
                _ => None,
            },
            _ => None,
        }
    }

    /// Upper-case label used in the pretty view.
    pub fn label(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
        }
    }
}

/// The level of a record, if its level field names one.
pub fn level_of(obj: &JsonObject) -> Option<Level> {
    LEVEL_KEYS
        .iter()
        .find_map(|k| find(obj, k).and_then(Level::from_value))
}

/// The level filter (`L`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LevelFilter {
    /// Show everything.
    #[default]
    All,
    /// Show `warn` and more severe, plus lines without a level.
    WarnUp,
    /// Show `error` and more severe, plus lines without a level.
    ErrorUp,
}

impl LevelFilter {
    /// The next filter in the `L` cycle: all → warn+ → error+ → all.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::WarnUp,
            Self::WarnUp => Self::ErrorUp,
            Self::ErrorUp => Self::All,
        }
    }

    /// Short label for the status line; empty for [`LevelFilter::All`].
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "",
            Self::WarnUp => "warn+",
            Self::ErrorUp => "error+",
        }
    }

    /// Whether a line with `level` passes this filter.
    pub fn allows(self, level: Option<Level>) -> bool {
        let min = match self {
            Self::All => return true,
            Self::WarnUp => Level::Warn,
            Self::ErrorUp => Level::Error,
        };
        level.is_none_or(|l| l >= min)
    }
}

/// Style for a level in the pretty view: error red, warn yellow, info plain,
/// debug and trace dim.
pub fn level_style(theme: &Theme, level: Level) -> Style {
    match level {
        Level::Error | Level::Fatal => theme.row_error,
        Level::Warn => theme.row_warn,
        Level::Info => Style::default(),
        Level::Debug | Level::Trace => Style::default().add_modifier(Modifier::DIM),
    }
}

/// Styled pieces of a record in pretty form, in display order. Concatenating
/// the text of the pieces gives the displayed line. Returns an empty vector for
/// an empty object.
pub fn pretty_segments(obj: &JsonObject, theme: &Theme) -> Vec<(String, Style)> {
    let mut rest = obj.clone();
    let dim = Style::default().add_modifier(Modifier::DIM);
    let time = take_first(&mut rest, TIME_KEYS, |v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let level = take_first(&mut rest, LEVEL_KEYS, Level::from_value);
    let msg = take_first(&mut rest, MSG_KEYS, |v| v.as_str().map(str::to_owned));

    let mut out: Vec<(String, Style)> = Vec::new();
    let sep = |out: &mut Vec<(String, Style)>| {
        if !out.is_empty() {
            out.push((" ".to_owned(), Style::default()));
        }
    };
    if let Some(t) = time {
        sep(&mut out);
        out.push((t, dim));
    }
    if let Some(l) = level {
        sep(&mut out);
        out.push((format!("{:<5}", l.label()), level_style(theme, l)));
    }
    if let Some(m) = msg {
        sep(&mut out);
        out.push((m, Style::default()));
    }
    for (k, v) in &rest {
        sep(&mut out);
        out.push((format!("{k}={}", render_value(v)), dim));
    }
    out
}

/// A compiled `/` query in JSON mode: field clauses plus a text clause.
#[derive(Debug, Clone)]
pub struct JsonQuery {
    clauses: Vec<FieldClause>,
    text: FilterSpec,
}

#[derive(Debug, Clone)]
struct FieldClause {
    field: String,
    op: Op,
}

#[derive(Debug, Clone)]
enum Op {
    /// Case-insensitive equality with the lower-cased value.
    Eq(String),
    /// `k9rs-filter` match (smart case, regex).
    Match(FilterSpec),
}

impl JsonQuery {
    /// Compile `query`. Returns `None` when it has no field clause, in which
    /// case the caller should use the plain text filter for the whole query.
    pub fn parse(query: &str) -> Option<Self> {
        let mut clauses = Vec::new();
        let mut words = Vec::new();
        for term in query.split_whitespace() {
            match parse_clause(term) {
                Some(c) => clauses.push(c),
                None => words.push(term),
            }
        }
        if clauses.is_empty() {
            return None;
        }
        Some(Self {
            clauses,
            text: FilterSpec::compile(&words.join(" ")),
        })
    }

    /// The text clause, for highlighting matches in the displayed line.
    pub fn text_spec(&self) -> &FilterSpec {
        &self.text
    }

    /// Whether a line passes. `obj` is the parsed record (if the line is JSON),
    /// `text` the raw line.
    pub fn matches(&self, obj: Option<&JsonObject>, text: &str) -> bool {
        let Some(obj) = obj else {
            return false;
        };
        self.clauses.iter().all(|c| c.matches(obj)) && self.text.matches(text)
    }
}

impl FieldClause {
    fn matches(&self, obj: &JsonObject) -> bool {
        let Some(v) = find(obj, &self.field) else {
            return false;
        };
        match &self.op {
            Op::Eq(want) => value_text(v).to_ascii_lowercase() == *want,
            Op::Match(spec) => spec.matches(&value_text(v)),
        }
    }
}

fn parse_clause(term: &str) -> Option<FieldClause> {
    let pos = term.find(['=', '~'])?;
    let (field, rest) = term.split_at(pos);
    let valid_name = !field.is_empty()
        && field
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'));
    if !valid_name {
        return None;
    }
    let value = &rest[1..];
    let op = if rest.starts_with('=') {
        Op::Eq(value.to_ascii_lowercase())
    } else {
        Op::Match(FilterSpec::compile(value))
    };
    Some(FieldClause {
        field: field.to_owned(),
        op,
    })
}

/// Look up `key`: a flat key first, then a dotted path into nested objects.
fn find<'a>(obj: &'a JsonObject, key: &str) -> Option<&'a Value> {
    if let Some(v) = obj.get(key) {
        return Some(v);
    }
    let (head, rest) = key.split_once('.')?;
    find(obj.get(head)?.as_object()?, rest)
}

/// Remove `key` (flat or dotted) and return its value. Nested parents left
/// empty are removed too.
fn take(obj: &mut JsonObject, key: &str) -> Option<Value> {
    if let Some(v) = obj.remove(key) {
        return Some(v);
    }
    let (head, rest) = key.split_once('.')?;
    let child = obj.get_mut(head)?.as_object_mut()?;
    let v = take(child, rest)?;
    if child.is_empty() {
        obj.remove(head);
    }
    Some(v)
}

/// Take the first of `keys` whose value `conv` accepts.
fn take_first<T>(
    obj: &mut JsonObject,
    keys: &[&str],
    conv: impl Fn(&Value) -> Option<T>,
) -> Option<T> {
    for k in keys {
        if let Some(t) = find(obj, k).and_then(&conv) {
            take(obj, k);
            return Some(t);
        }
    }
    None
}

/// A value as filter text: strings without quotes, everything else as JSON.
fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A value as `key=value` text: strings with spaces or empty are quoted.
fn render_value(v: &Value) -> String {
    match v {
        Value::String(s) if s.is_empty() || s.contains(char::is_whitespace) => format!("\"{s}\""),
        other => value_text(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(s: &str) -> JsonObject {
        detect(s).expect("test record is a JSON object")
    }

    #[test]
    fn detects_only_json_objects() {
        assert!(detect(r#"{"level":"info"}"#).is_some());
        assert!(detect(r#"   {"msg":"indented"}"#).is_some());
        assert!(detect("plain text").is_none());
        assert!(detect("[1,2,3]").is_none(), "arrays are not records");
        assert!(detect(r#"{"unterminated": "#).is_none());
        assert!(detect("{not json}").is_none());
        assert!(detect("").is_none());
    }

    #[test]
    fn levels_parse_names_and_pino_numbers() {
        assert_eq!(Level::parse("WARNING"), Some(Level::Warn));
        assert_eq!(Level::parse("err"), Some(Level::Error));
        assert_eq!(Level::parse("nope"), None);
        let pino = obj(r#"{"level":50,"msg":"x"}"#);
        assert_eq!(level_of(&pino), Some(Level::Error));
        let nested = obj(r#"{"log":{"level":"debug"}}"#);
        assert_eq!(level_of(&nested), Some(Level::Debug));
        assert!(Level::Fatal > Level::Error && Level::Error > Level::Warn);
    }

    #[test]
    fn level_filter_cycles_and_admits_unlevelled_lines() {
        let f = LevelFilter::All.next();
        assert_eq!(f, LevelFilter::WarnUp);
        assert_eq!(f.next(), LevelFilter::ErrorUp);
        assert_eq!(f.next().next(), LevelFilter::All);
        assert!(LevelFilter::WarnUp.allows(Some(Level::Warn)));
        assert!(!LevelFilter::WarnUp.allows(Some(Level::Info)));
        assert!(!LevelFilter::ErrorUp.allows(Some(Level::Warn)));
        assert!(LevelFilter::ErrorUp.allows(None), "unlevelled lines stay");
    }

    #[test]
    fn field_clauses_match_json_and_reject_plain_lines() {
        let q = JsonQuery::parse("level=ERROR").expect("field clause");
        let rec = obj(r#"{"level":"error","msg":"boom"}"#);
        assert!(q.matches(Some(&rec), "raw"));
        assert!(!q.matches(None, "level=error"));
        let other = obj(r#"{"level":"info"}"#);
        assert!(!q.matches(Some(&other), "raw"));
        assert!(!q.matches(Some(&obj(r#"{"msg":"no level"}"#)), "raw"));
    }

    #[test]
    fn dotted_paths_and_regex_clauses() {
        let rec = obj(r#"{"req":{"method":"GET","path":"/api/items"},"msg":"timeout after 5s"}"#);
        let get = JsonQuery::parse("req.method=get").unwrap();
        assert!(get.matches(Some(&rec), ""));
        let re = JsonQuery::parse("msg~time(out|d)").unwrap();
        assert!(re.matches(Some(&rec), ""));
        let miss = JsonQuery::parse("msg~refused").unwrap();
        assert!(!miss.matches(Some(&rec), ""));
    }

    #[test]
    fn mixed_query_ands_fields_with_text() {
        let q = JsonQuery::parse("level=error db").unwrap();
        let hit = obj(r#"{"level":"error","msg":"db down"}"#);
        assert!(q.matches(Some(&hit), r#"{"level":"error","msg":"db down"}"#));
        let no_text = obj(r#"{"level":"error","msg":"cache down"}"#);
        assert!(!q.matches(Some(&no_text), r#"{"level":"error","msg":"cache down"}"#));
    }

    #[test]
    fn plain_queries_are_not_field_queries() {
        assert!(JsonQuery::parse("connection reset").is_none());
        assert!(JsonQuery::parse("!debug").is_none());
        // Field-looking text that is not a valid name stays text.
        assert!(JsonQuery::parse("=oops").is_none());
        assert!(JsonQuery::parse("a b=c d").is_some());
    }

    #[test]
    fn pretty_takes_known_fields_and_sorts_the_rest() {
        let theme = Theme::default();
        let rec = obj(
            r#"{"ts":"2026-12-21T10:00:00Z","severity":"warn","message":"slow request","path":"/a b","n":3,"empty":"","log":{"level":"info","x":1}}"#,
        );
        let text: String = pretty_segments(&rec, &theme)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(
            text,
            r#"2026-12-21T10:00:00Z WARN  slow request empty="" log={"level":"info","x":1} n=3 path="/a b""#
        );
    }

    #[test]
    fn pretty_level_colours_follow_the_theme() {
        let theme = Theme::default();
        let style_of = |json: &str| {
            pretty_segments(&obj(json), &theme)
                .into_iter()
                .find(|(s, _)| matches!(s.trim_end(), "ERROR" | "DEBUG" | "WARN" | "INFO"))
                .map(|(_, st)| st)
                .expect("level segment")
        };
        assert_eq!(style_of(r#"{"level":"error"}"#), theme.row_error);
        assert_eq!(style_of(r#"{"level":"warn"}"#), theme.row_warn);
        assert_eq!(style_of(r#"{"level":"info"}"#), Style::default());
        assert_eq!(
            style_of(r#"{"level":"debug"}"#),
            Style::default().add_modifier(Modifier::DIM)
        );
    }
}
