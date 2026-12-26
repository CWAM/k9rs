//! A tiny JSONPath subset, enough for k9s `views.yaml` custom columns.
//!
//! Supported syntax (a leading `$` and surrounding `{}` are optional):
//!
//! | Expression | Meaning |
//! |---|---|
//! | `.a.b` | object field access |
//! | `.a[0]` | array index |
//! | `.a[*].b` / `.a.*` | every element / value (results are joined by the caller) |
//! | `.metadata.labels['app.kubernetes.io/name']` | quoted key (`'` or `"`) |
//! | `.metadata.labels.app\.kubernetes\.io/name` | escaped dot in a key |
//! | `.a[-1]` | index from the end |
//! | `.status.conditions[?(@.type=="Ready")].status` | elements whose field is (`==`) or is not (`!=`) a literal |

use std::fmt;

use serde_json::Value;

/// Error from [`Path::parse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathError {
    /// The offending expression.
    pub expr: String,
    /// What was wrong.
    pub reason: &'static str,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid path {:?}: {}", self.expr, self.reason)
    }
}

impl std::error::Error for PathError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Field(Box<str>),
    Index(usize),
    FromEnd(usize),
    Wildcard,
    Filter(Box<Filter>),
}

/// `?(@<path> == <literal>)`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Filter {
    path: Path,
    equals: bool,
    literal: Value,
}

impl Filter {
    fn matches(&self, v: &Value) -> bool {
        // A missing field matches neither comparison.
        self.path
            .first(v)
            .is_some_and(|found| (*found == self.literal) == self.equals)
    }
}

/// The filter at the start of `rest` (which follows `[`), and how much of
/// `rest` it takes, the closing `]` included.
fn parse_filter(rest: &str) -> Option<(Filter, usize)> {
    let body = rest.strip_prefix("?(")?;
    let mut quote = None;
    let end = body.char_indices().find_map(|(i, c)| {
        match quote {
            Some(q) if c == q => quote = None,
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == ')' => return Some(i),
            _ => {}
        }
        None
    })?;
    body[end + 1..].strip_prefix(']')?;
    let condition = body[..end].trim().strip_prefix('@')?;
    let at = condition.find("==").or_else(|| condition.find("!="))?;
    let literal = condition[at + 2..].trim();
    let literal = match literal.strip_prefix('\'') {
        Some(quoted) => Value::String(quoted.strip_suffix('\'')?.to_owned()),
        None => serde_json::from_str(literal).ok()?,
    };
    let filter = Filter {
        path: Path::parse(&condition[..at]).ok()?,
        equals: condition[at..].starts_with("=="),
        literal,
    };
    Some((filter, 2 + end + 2))
}

/// A parsed path expression. Cheap to evaluate; parse once, evaluate many times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    segs: Vec<Seg>,
    wildcard: bool,
}

impl Path {
    /// Parse an expression such as `.status.containerStatuses[*].name`.
    pub fn parse(expr: &str) -> Result<Self, PathError> {
        let err = |reason| PathError {
            expr: expr.to_owned(),
            reason,
        };
        let mut s = expr.trim();
        if let Some(inner) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
            s = inner.trim();
        }
        s = s.strip_prefix('$').unwrap_or(s);
        let b = s.as_bytes();
        let mut segs = Vec::new();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'.' => {
                    i += 1;
                    let mut name = String::new();
                    let mut start = i;
                    while i < b.len() && b[i] != b'.' && b[i] != b'[' {
                        if b[i] == b'\\' && b.get(i + 1) == Some(&b'.') {
                            name.push_str(&s[start..i]);
                            start = i + 1;
                            i += 1;
                        }
                        i += 1;
                    }
                    name.push_str(&s[start..i]);
                    match name.as_str() {
                        "" => return Err(err("empty field name")),
                        "*" => segs.push(Seg::Wildcard),
                        _ => segs.push(Seg::Field(name.into())),
                    }
                }
                b'[' => {
                    i += 1;
                    let rest = &s[i..];
                    let close = match rest.as_bytes().first() {
                        Some(q @ (b'\'' | b'"')) => {
                            let body = &rest[1..];
                            let end = body
                                .find(*q as char)
                                .ok_or_else(|| err("unterminated quoted key"))?;
                            segs.push(Seg::Field(body[..end].into()));
                            if body.as_bytes().get(end + 1) != Some(&b']') {
                                return Err(err("expected ']' after quoted key"));
                            }
                            1 + end + 2
                        }
                        Some(b'?') => {
                            let (filter, len) =
                                parse_filter(rest).ok_or_else(|| err("unsupported filter"))?;
                            segs.push(Seg::Filter(Box::new(filter)));
                            len
                        }
                        _ => {
                            let end = rest.find(']').ok_or_else(|| err("missing ']'"))?;
                            let inner = rest[..end].trim();
                            if inner == "*" {
                                segs.push(Seg::Wildcard);
                            } else if let Some(n) = inner.strip_prefix('-') {
                                let n = n.parse().map_err(|_| err("bad array index"))?;
                                segs.push(Seg::FromEnd(n));
                            } else {
                                let n = inner.parse().map_err(|_| err("bad array index"))?;
                                segs.push(Seg::Index(n));
                            }
                            end + 1
                        }
                    };
                    i += close;
                }
                _ if i == 0 => {
                    // bare leading identifier: `metadata.name`
                    let start = i;
                    while i < b.len() && b[i] != b'.' && b[i] != b'[' {
                        i += 1;
                    }
                    segs.push(Seg::Field(s[start..i].into()));
                }
                _ => return Err(err("unexpected character")),
            }
        }
        let wildcard = segs
            .iter()
            .any(|s| matches!(s, Seg::Wildcard | Seg::Filter(_)));
        Ok(Self { segs, wildcard })
    }

    /// Whether the path can yield more than one value.
    pub fn is_multi(&self) -> bool {
        self.wildcard
    }

    /// The first matching value, without allocating for wildcard-free paths.
    pub fn first<'a>(&self, root: &'a Value) -> Option<&'a Value> {
        if !self.wildcard {
            let mut cur = root;
            for seg in &self.segs {
                cur = step(cur, seg)?;
            }
            return Some(cur);
        }
        self.select(root).into_iter().next()
    }

    /// Every matching value (wildcards fan out), in document order.
    pub fn select<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        let mut cur = vec![root];
        for seg in &self.segs {
            let mut next = Vec::with_capacity(cur.len());
            for v in cur {
                match seg {
                    Seg::Wildcard => match v {
                        Value::Array(a) => next.extend(a.iter()),
                        Value::Object(o) => next.extend(o.values()),
                        _ => {}
                    },
                    Seg::Filter(filter) => {
                        let items = v.as_array().into_iter().flatten();
                        next.extend(items.filter(|i| filter.matches(i)));
                    }
                    other => next.extend(step(v, other)),
                }
            }
            cur = next;
        }
        cur
    }
}

fn step<'a>(v: &'a Value, seg: &Seg) -> Option<&'a Value> {
    match seg {
        Seg::Field(f) => v.get(&**f),
        Seg::Index(i) => v.get(*i),
        Seg::FromEnd(n) => {
            let a = v.as_array()?;
            a.get(a.len().checked_sub(*n)?)
        }
        Seg::Wildcard | Seg::Filter(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj() -> Value {
        json!({
            "metadata": {"name": "p", "labels": {"app.kubernetes.io/name": "web", "tier": "fe"}},
            "spec": {"containers": [{"name": "a", "image": "i1"}, {"name": "b", "image": "i2"}]},
            "n": 3
        })
    }

    fn one(expr: &str) -> Option<Value> {
        Path::parse(expr).unwrap().first(&obj()).cloned()
    }

    #[test]
    fn fields_indexes_quoted_keys_and_wildcards() {
        for (expr, want) in [
            (".metadata.name", Some(json!("p"))),
            ("$.metadata.name", Some(json!("p"))),
            ("{.metadata.name}", Some(json!("p"))),
            ("metadata.name", Some(json!("p"))),
            (".spec.containers[1].image", Some(json!("i2"))),
            (".spec.containers[9].image", None),
            (".nope.deeper", None),
            (
                ".metadata.labels['app.kubernetes.io/name']",
                Some(json!("web")),
            ),
            (r#".metadata.labels["tier"]"#, Some(json!("fe"))),
        ] {
            assert_eq!(one(expr), want, "{expr}");
        }
        let p = Path::parse(".spec.containers[*].name").unwrap();
        assert!(p.is_multi());
        let o = obj();
        let got: Vec<_> = p.select(&o).into_iter().cloned().collect();
        assert_eq!(got, vec![json!("a"), json!("b")]);
        let p = Path::parse(".metadata.labels.*").unwrap();
        assert_eq!(p.select(&o).len(), 2);
    }

    #[test]
    fn filters_escapes_and_indexes_from_the_end() {
        for (expr, want) in [
            (
                ".spec.containers[?(@.name==\"b\")].image",
                Some(json!("i2")),
            ),
            (
                ".spec.containers[?(@.name != 'a')].image",
                Some(json!("i2")),
            ),
            (".spec.containers[?(@.name==\"z\")].image", None),
            (".spec.containers[-1].name", Some(json!("b"))),
            (".spec.containers[-3].name", None),
            (
                r".metadata.labels.app\.kubernetes\.io/name",
                Some(json!("web")),
            ),
        ] {
            assert_eq!(one(expr), want, "{expr}");
        }
        for bad in [".a[?(@.b)]", ".a[?(@.b==)]", ".a[?(@.b=='x']"] {
            assert!(Path::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn errors() {
        for bad in [".a..b", ".a[", ".a[x]", ".a['x", ".a['x'"] {
            assert!(Path::parse(bad).is_err(), "{bad}");
        }
    }
}
