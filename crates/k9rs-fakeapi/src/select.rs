//! Label and field selectors.

use serde_json::Value;

/// One selector requirement.
#[derive(Debug, Clone)]
enum Req {
    Eq(String, String),
    Ne(String, String),
    In(String, Vec<String>),
    NotIn(String, Vec<String>),
    Exists(String),
    Missing(String),
}

/// A parsed label selector.
#[derive(Debug, Clone, Default)]
pub struct Selector(Vec<Req>);

fn split_top(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (vec![], 0usize, 0usize);
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out.into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

fn set(s: &str) -> Vec<String> {
    s.trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(',')
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

impl Selector {
    /// Parse `a=b,c!=d,e in (x,y),!f,g`. Unparseable parts are ignored.
    pub fn parse(s: &str) -> Self {
        let mut reqs = vec![];
        for part in split_top(s) {
            if let Some((k, v)) = part.split_once("!=") {
                reqs.push(Req::Ne(k.trim().into(), v.trim().into()));
            } else if let Some((k, v)) = part.split_once("==").or_else(|| part.split_once('=')) {
                reqs.push(Req::Eq(k.trim().into(), v.trim().into()));
            } else if let Some((k, v)) = part.split_once(" notin ") {
                reqs.push(Req::NotIn(k.trim().into(), set(v)));
            } else if let Some((k, v)) = part.split_once(" in ") {
                reqs.push(Req::In(k.trim().into(), set(v)));
            } else if let Some(k) = part.strip_prefix('!') {
                reqs.push(Req::Missing(k.trim().into()));
            } else {
                reqs.push(Req::Exists(part.into()));
            }
        }
        Self(reqs)
    }

    /// Does `labels` (a JSON object or null) satisfy every requirement?
    pub fn matches_labels(&self, labels: &Value) -> bool {
        let get = |k: &str| labels.get(k).and_then(Value::as_str);
        self.0.iter().all(|r| match r {
            Req::Eq(k, v) => get(k) == Some(v),
            Req::Ne(k, v) => get(k) != Some(v.as_str()),
            Req::In(k, vs) => get(k).is_some_and(|x| vs.iter().any(|v| v == x)),
            Req::NotIn(k, vs) => get(k).is_none_or(|x| vs.iter().all(|v| v != x)),
            Req::Exists(k) => get(k).is_some(),
            Req::Missing(k) => get(k).is_none(),
        })
    }

    /// Match against `obj.metadata.labels`.
    pub fn matches(&self, obj: &Value) -> bool {
        self.matches_labels(obj.pointer("/metadata/labels").unwrap_or(&Value::Null))
    }
}

/// A parsed field selector (`metadata.name=x,spec.nodeName!=y`). Any dotted path is
/// supported, a superset of what the real server allows.
#[derive(Debug, Clone, Default)]
pub struct FieldSelector(Vec<(String, String, bool)>);

impl FieldSelector {
    /// Parse; `==`, `=` and `!=` are understood.
    pub fn parse(s: &str) -> Self {
        Self(
            split_top(s)
                .into_iter()
                .filter_map(|p| {
                    if let Some((k, v)) = p.split_once("!=") {
                        Some((k.trim().into(), v.trim().into(), false))
                    } else {
                        p.split_once("==")
                            .or_else(|| p.split_once('='))
                            .map(|(k, v)| (k.trim().into(), v.trim().into(), true))
                    }
                })
                .collect(),
        )
    }

    /// Does `obj` satisfy every requirement? Missing fields compare as `""`.
    pub fn matches(&self, obj: &Value) -> bool {
        self.0.iter().all(|(path, want, eq)| {
            let ptr = format!("/{}", path.replace('.', "/"));
            let got = match obj.pointer(&ptr) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(v) => v.to_string(),
            };
            (got == *want) == *eq
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn labels() {
        let o = json!({"metadata": {"labels": {"app": "web", "tier": "fe"}}});
        assert!(Selector::parse("app=web,tier in (fe,be)").matches(&o));
        assert!(Selector::parse("app!=db,!zone,tier").matches(&o));
        assert!(!Selector::parse("app notin (web)").matches(&o));
    }

    #[test]
    fn fields() {
        let o = json!({"metadata": {"name": "a"}, "spec": {"nodeName": "n1"}});
        assert!(FieldSelector::parse("metadata.name=a,spec.nodeName==n1").matches(&o));
        assert!(FieldSelector::parse("spec.nodeName!=n2,status.phase=").matches(&o));
        assert!(!FieldSelector::parse("metadata.name!=a").matches(&o));
    }
}
