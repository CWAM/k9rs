//! YAML loading with miette diagnostics and unknown-field warnings.
//!
//! A bad file never panics: callers get a [`ConfigError`] (renderable with
//! miette, including file/line/column) and decide to skip it.

use crate::k9s::KeymapFile;
use std::fmt;
use std::path::{Path, PathBuf};

use miette::{NamedSource, SourceSpan};
use serde::de::DeserializeOwned;

/// Largest config file we will read (guards against pointing at a huge file).
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Errors loading configuration.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
pub enum ConfigError {
    /// The YAML could not be parsed or did not match the expected shape.
    #[error("invalid {what}: {message}")]
    #[diagnostic(code(k9rs::config::parse))]
    Yaml {
        /// What was being parsed (e.g. `config.yaml`).
        what: String,
        /// The parser's message.
        message: String,
        /// 1-based line, when known.
        line: Option<u32>,
        /// 1-based column, when known.
        column: Option<u32>,
        /// File contents for the snippet.
        #[source_code]
        src: NamedSource<String>,
        /// Offending location.
        #[label("here")]
        span: Option<SourceSpan>,
    },
    /// The file could not be read.
    #[error("cannot read {}: {source}", path.display())]
    #[diagnostic(code(k9rs::config::io))]
    Io {
        /// Path.
        path: PathBuf,
        /// Cause.
        #[source]
        source: std::io::Error,
    },
    /// The file is larger than [`MAX_FILE_BYTES`].
    #[error("{} is too large ({size} bytes)", path.display())]
    #[diagnostic(code(k9rs::config::too_large))]
    TooLarge {
        /// Path.
        path: PathBuf,
        /// Size in bytes.
        size: u64,
    },
}

impl ConfigError {
    /// `(line, column)` of a YAML error, when known.
    pub fn position(&self) -> Option<(u32, u32)> {
        match self {
            Self::Yaml {
                line: Some(l),
                column: Some(c),
                ..
            } => Some((*l, *c)),
            _ => None,
        }
    }

    /// One-line summary with position: `name:line:col: message`.
    pub fn summary(&self) -> String {
        match self {
            Self::Yaml {
                src,
                message,
                line,
                column,
                ..
            } => match (line, column) {
                (Some(l), Some(c)) => format!("{}:{l}:{c}: {message}", src.name()),
                _ => format!("{}: {message}", src.name()),
            },
            other => other.to_string(),
        }
    }
}

/// A non-fatal problem with a config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// File the warning is about (display name; may be a logical name).
    pub file: String,
    /// Message.
    pub message: String,
    /// 1-based line, when known.
    pub line: Option<u32>,
    /// 1-based column, when known.
    pub column: Option<u32>,
    /// Dotted path of the offending field, for unknown-field warnings.
    pub path: Option<String>,
    /// The whole file was left out: it could not be read or parsed.
    pub skipped: bool,
}

impl Warning {
    /// A warning without position.
    pub fn new(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            message: message.into(),
            line: None,
            column: None,
            path: None,
            skipped: false,
        }
    }

    /// The warning for a file that was left out as a whole.
    pub fn skipped_file(file: impl Into<String>, why: &ConfigError) -> Self {
        Self {
            skipped: true,
            ..Self::new(file, format!("skipped: {}", why.summary()))
        }
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(l), Some(c)) => write!(f, "{}:{l}:{c}: {}", self.file, self.message),
            _ => write!(f, "{}: {}", self.file, self.message),
        }
    }
}

/// A parsed value plus the warnings produced while parsing it.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded<T> {
    /// The value.
    pub value: T,
    /// Unknown-field and similar warnings.
    pub warnings: Vec<Warning>,
}

/// Parse `src` as `T`. `name` is used in diagnostics. Unknown fields are
/// accepted and reported in [`Loaded::warnings`].
pub fn parse_str<T: DeserializeOwned>(name: &str, src: &str) -> Result<Loaded<T>, ConfigError> {
    let value: T = match serde_saphyr::from_str(src) {
        Ok(v) => v,
        // Go's YAML decoder treats `key:` (null) as the zero value; serde does not.
        Err(e) => from_without_nulls::<T>(src).ok_or_else(|| yaml_error(name, src, &e))?,
    };
    let warnings = unknown_fields::<T>(name, src);
    Ok(Loaded { value, warnings })
}

/// Parse `keymap.yaml`: like [`parse_str`], but only `true` and `false` are
/// booleans, so that the keys `y` and `n` need no quotes.
pub fn parse_keymap(name: &str, src: &str) -> Result<Loaded<KeymapFile>, ConfigError> {
    let options = serde_saphyr::options! { strict_booleans: true };
    let value =
        serde_saphyr::from_str_with_options(src, options).map_err(|e| yaml_error(name, src, &e))?;
    let warnings = unknown_fields::<KeymapFile>(name, src);
    Ok(Loaded { value, warnings })
}

/// Read and parse a file.
pub fn load_file<T: DeserializeOwned>(path: &Path) -> Result<Loaded<T>, ConfigError> {
    let src = read_limited(path)?;
    parse_str(&path.display().to_string(), &src)
}

/// Read a file as UTF-8 text, enforcing [`MAX_FILE_BYTES`].
pub fn read_limited(path: &Path) -> Result<String, ConfigError> {
    let io = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    let meta = std::fs::metadata(path).map_err(io)?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(ConfigError::TooLarge {
            path: path.to_owned(),
            size: meta.len(),
        });
    }
    std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_owned(),
        source,
    })
}

fn yaml_error(name: &str, src: &str, e: &serde_saphyr::Error) -> ConfigError {
    let loc = e.location();
    let (line, column) = loc.map_or((None, None), |l| {
        (u32::try_from(l.line()).ok(), u32::try_from(l.column()).ok())
    });
    let span = line.zip(column).and_then(|(l, c)| offset_of(src, l, c));
    ConfigError::Yaml {
        what: name.rsplit(['/', '\\']).next().unwrap_or(name).to_owned(),
        message: first_line(&e.to_string()),
        line,
        column,
        src: NamedSource::new(name, src.to_owned()),
        span: span.map(|o| SourceSpan::new(o.into(), 1)),
    }
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or(s).trim().to_owned()
}

/// Byte offset of 1-based `line`/`column` (columns count chars), clamped to the text.
fn offset_of(src: &str, line: u32, column: u32) -> Option<usize> {
    let mut start = 0usize;
    for (i, l) in src.split_inclusive('\n').enumerate() {
        if i + 1 == line as usize {
            let col = (column as usize).saturating_sub(1);
            let off = l.char_indices().nth(col).map_or(0, |(b, _)| b);
            return Some((start + off).min(src.len().saturating_sub(1)));
        }
        start += l.len();
    }
    None
}

/// Retry parsing with null-valued mapping entries removed.
fn from_without_nulls<T: DeserializeOwned>(src: &str) -> Option<T> {
    let mut v = serde_saphyr::from_str::<serde_json::Value>(src).ok()?;
    strip_nulls(&mut v);
    serde_json::from_value(v).ok()
}

fn strip_nulls(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            m.retain(|_, x| !x.is_null());
            m.values_mut().for_each(strip_nulls);
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

/// Paths of keys present in the YAML but ignored by `T`'s deserialiser.
fn unknown_fields<T: DeserializeOwned>(name: &str, src: &str) -> Vec<Warning> {
    let Ok(mut value) = serde_saphyr::from_str::<serde_json::Value>(src) else {
        return Vec::new();
    };
    strip_nulls(&mut value);
    let mut out = Vec::new();
    let res: Result<T, _> = serde_ignored::deserialize(value, |path| {
        let mut w = Warning::new(name, format!("unknown field `{path}` ignored"));
        w.path = Some(path.to_string());
        out.push(w);
    });
    drop(res);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::k9s::K9sFile;

    #[test]
    fn unknown_fields_warn() {
        let l = parse_str::<K9sFile>(
            "x.yaml",
            "k9s:\n  refreshRate: 3\n  bogus: 1\n  ui:\n    nope: true\n",
        )
        .unwrap();
        assert!((l.value.k9s.refresh_rate - 3.0).abs() < f32::EPSILON);
        let msgs: Vec<_> = l.warnings.iter().map(|w| w.message.clone()).collect();
        assert!(msgs.iter().any(|m| m.contains("k9s.bogus")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("k9s.ui.nope")), "{msgs:?}");
    }

    #[test]
    fn errors_have_positions() {
        let e = parse_str::<K9sFile>("x.yaml", "k9s:\n  refreshRate: [1\n").unwrap_err();
        assert!(e.position().is_some(), "{e:?}");
        let e = parse_str::<K9sFile>("x.yaml", "k9s:\n  logger:\n    tail: abc\n").unwrap_err();
        let (l, _) = e.position().unwrap();
        assert_eq!(l, 3);
        assert!(e.summary().starts_with("x.yaml:3:"));
    }
}
