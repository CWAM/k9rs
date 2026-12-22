//! Label and field selectors.

use k9rs_filter::{FilterError, LabelSelector, labels_of};
use serde_json::Value;

/// A label selector as the server applies it: empty selects everything, and one
/// that does not parse selects nothing.
#[derive(Debug, Clone)]
pub struct Selector(Option<Result<LabelSelector, FilterError>>);

impl Selector {
    /// Parse a `labelSelector` query value.
    pub fn parse(s: &str) -> Self {
        Self((!s.trim().is_empty()).then(|| LabelSelector::parse(s)))
    }

    /// Match against `obj.metadata.labels`.
    pub fn matches(&self, obj: &Value) -> bool {
        match &self.0 {
            None => true,
            Some(Ok(selector)) => selector.matches(&labels_of(obj)),
            Some(Err(_)) => false,
        }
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
            s.split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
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
        assert!(Selector::parse("").matches(&o));
        assert!(!Selector::parse("app in web").matches(&o));
    }

    #[test]
    fn fields() {
        let o = json!({"metadata": {"name": "a"}, "spec": {"nodeName": "n1"}});
        assert!(FieldSelector::parse("metadata.name=a,spec.nodeName==n1").matches(&o));
        assert!(FieldSelector::parse("spec.nodeName!=n2,status.phase=").matches(&o));
        assert!(!FieldSelector::parse("metadata.name!=a").matches(&o));
    }
}
