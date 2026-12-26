//! Variable environment for plugin arguments (k9s `Env`, `internal/view/env.go`).
//!
//! Variables are referenced as `$NAME`, `${NAME}`, `$!NAME` or `${!NAME}`; the
//! `!` inverts a boolean value. Names are matched case-insensitively and are
//! stored upper-cased. Unknown references are left as written. Substitution
//! runs in one pass, so a value that itself contains `$NAME` is never expanded
//! again.

use std::collections::BTreeMap;

/// Placeholder k9s uses for context facts it cannot determine.
pub const NA: &str = "n/a";

/// Cluster facts from the active kubeconfig context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClusterInfo {
    /// Active context name; `None` becomes [`NA`].
    pub context: Option<String>,
    /// Cluster name; `None` becomes [`NA`].
    pub cluster: Option<String>,
    /// User name; `None` becomes [`NA`].
    pub user: Option<String>,
    /// Groups; `None` becomes [`NA`], otherwise joined with `,`.
    pub groups: Option<Vec<String>>,
    /// Kubeconfig path from flags or `KUBECONFIG`; empty when unset.
    pub kubeconfig: Option<String>,
}

/// The selected row and view state a plugin is run against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// Cluster facts.
    pub cluster: ClusterInfo,
    /// Namespace of the selected object; empty for cluster-scoped objects.
    pub namespace: String,
    /// Name of the selected object (or container name in a container view).
    pub name: String,
    /// Owning pod, set in the container view.
    pub pod: Option<String>,
    /// Every column of the table, including wide columns, as `(header, cell)`.
    pub columns: Vec<(String, String)>,
    /// Command-bar filter text; when empty, `FILTER` falls back to `name`.
    pub filter: String,
    /// Resource group (`G`), empty for the core group.
    pub resource_group: String,
    /// Resource version (`V`).
    pub resource_version: String,
    /// Resource plural (`R`).
    pub resource_name: String,
}

/// Expansion environment: upper-cased name → value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vars {
    map: BTreeMap<String, String>,
}

impl Vars {
    /// An empty environment.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build the environment k9s would build for `sel`.
    pub fn from_selection(sel: &Selection) -> Self {
        let mut v = Self::new();
        let c = &sel.cluster;
        v.set("CONTEXT", c.context.as_deref().unwrap_or(NA));
        v.set("CLUSTER", c.cluster.as_deref().unwrap_or(NA));
        v.set("USER", c.user.as_deref().unwrap_or(NA));
        let groups = c
            .groups
            .as_ref()
            .map_or_else(|| NA.to_owned(), |g| g.join(","));
        v.set("GROUPS", groups);
        v.set("KUBECONFIG", c.kubeconfig.as_deref().unwrap_or(""));

        v.set("NAMESPACE", &sel.namespace);
        v.set("NAME", &sel.name);
        if let Some(pod) = &sel.pod {
            v.set("POD", pod);
        }
        for (header, cell) in &sel.columns {
            v.set(&format!("COL-{header}"), cell);
        }
        // k9s quirk, kept: with no filter text, `$FILTER` is the object name.
        let filter = if sel.filter.is_empty() {
            &sel.name
        } else {
            &sel.filter
        };
        v.set("FILTER", filter);
        v.set("RESOURCE_GROUP", &sel.resource_group);
        v.set("RESOURCE_VERSION", &sel.resource_version);
        v.set("RESOURCE_NAME", &sel.resource_name);
        v
    }

    /// Set `key` (stored upper-cased).
    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        self.map.insert(key.to_ascii_uppercase(), value.into());
    }

    /// Look up `key` case-insensitively.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(&key.to_ascii_uppercase()).map(String::as_str)
    }

    /// Add prompted inputs as `INPUT_<NAME>`.
    pub fn insert_inputs(&mut self, values: &BTreeMap<String, String>) {
        for (name, value) in values {
            self.set(&format!("INPUT_{name}"), value.as_str());
        }
    }

    /// Expand every reference in `template` in a single pass.
    pub fn expand(&self, template: &str) -> String {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(i) = rest.find('$') {
            out.push_str(&rest[..i]);
            let at = &rest[i..];
            if let Some((len, text)) = self.match_at(at) {
                out.push_str(&text);
                rest = &at[len..];
            } else {
                out.push('$');
                rest = &at[1..];
            }
        }
        out.push_str(rest);
        out
    }

    /// The `(name, value)` of every reference [`Vars::expand`] would replace
    /// in `template`, names upper-cased.
    pub fn references(&self, template: &str) -> Vec<(String, String)> {
        template
            .match_indices('$')
            .filter_map(|(i, _)| {
                let at = &template[i..];
                let (len, value) = self.match_at(at)?;
                let name = at[..len].trim_matches(['$', '{', '}', '!']);
                Some((name.to_ascii_uppercase(), value))
            })
            .collect()
    }

    /// Match one reference at the start of `s` (which begins with `$`).
    /// Returns the consumed length and the replacement text.
    fn match_at(&self, s: &str) -> Option<(usize, String)> {
        let (inverse, name, consumed) = if let Some(braced) = s.strip_prefix("${") {
            let (inverse, body) = match braced.strip_prefix('!') {
                Some(b) => (true, b),
                None => (false, braced),
            };
            let end = body.find('}')?;
            let name = &body[..end];
            let valid = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-%/: ".contains(&b));
            if !valid {
                return None;
            }
            let consumed = 2 + usize::from(inverse) + end + 1;
            (inverse, name, consumed)
        } else {
            let body = &s[1..];
            let (inverse, body) = match body.strip_prefix('!') {
                Some(b) => (true, b),
                None => (false, body),
            };
            let len = body
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                .count();
            if len == 0 {
                return None;
            }
            (inverse, &body[..len], 1 + usize::from(inverse) + len)
        };
        let value = self.get(name)?;
        Some((consumed, render(value, inverse)))
    }
}

/// k9s rendering: a non-numeric boolean-looking value becomes `true`/`false`,
/// inverted when the reference used `!`.
fn render(value: &str, inverse: bool) -> String {
    if value.parse::<f64>().is_ok() {
        return value.to_owned();
    }
    let parsed = match value {
        "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    };
    match parsed {
        Some(b) => (b != inverse).to_string(),
        None => value.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel() -> Selection {
        Selection {
            cluster: ClusterInfo {
                context: Some("dev".into()),
                cluster: Some("kind-dev".into()),
                user: None,
                groups: Some(vec!["system:masters".into(), "ops".into()]),
                kubeconfig: None,
            },
            namespace: "web".into(),
            name: "api-7f".into(),
            pod: None,
            columns: vec![
                ("NAME".into(), "api-7f".into()),
                ("STATUS".into(), "Running".into()),
            ],
            filter: String::new(),
            resource_group: "apps".into(),
            resource_version: "v1".into(),
            resource_name: "deployments".into(),
        }
    }

    #[test]
    fn expands_plain_and_braced_names_case_insensitively() {
        let v = Vars::from_selection(&sel());
        assert_eq!(v.expand("-n $NAMESPACE"), "-n web");
        assert_eq!(v.expand("${NAMESPACE}/${name}"), "web/api-7f");
        assert_eq!(v.expand("$namespace"), "web");
        assert_eq!(v.expand("$COL-STATUS"), "Running");
        assert_eq!(v.expand("${COL-STATUS}!"), "Running!");
        assert_eq!(
            v.expand("$RESOURCE_NAME.$RESOURCE_GROUP"),
            "deployments.apps"
        );
    }

    #[test]
    fn cluster_facts_default_like_k9s() {
        let v = Vars::from_selection(&sel());
        assert_eq!(v.get("CONTEXT"), Some("dev"));
        assert_eq!(v.get("USER"), Some("n/a"));
        assert_eq!(v.get("GROUPS"), Some("system:masters,ops"));
        assert_eq!(v.get("KUBECONFIG"), Some(""));
    }

    #[test]
    fn filter_falls_back_to_name_and_pod_needs_the_container_view() {
        let mut s = sel();
        let v = Vars::from_selection(&s);
        assert_eq!(v.expand("$FILTER $POD"), "api-7f $POD");
        s.filter = "api".into();
        s.pod = Some("api-7f".into());
        let v = Vars::from_selection(&s);
        assert_eq!(v.expand("$FILTER $POD"), "api api-7f");
    }

    #[test]
    fn unknown_references_are_left_as_written() {
        let v = Vars::from_selection(&sel());
        assert_eq!(
            v.expand("cost $5 $ $NOPE ${NOPE}"),
            "cost $5 $ $NOPE ${NOPE}"
        );
        // `-` is part of the name, so this is the unknown key `NAME-X`.
        assert_eq!(v.expand("$NAME-x"), "$NAME-x");
        assert_eq!(v.expand("${a.b}"), "${a.b}");
    }

    #[test]
    fn inputs_and_inverse_booleans() {
        let mut v = Vars::from_selection(&sel());
        let inputs = BTreeMap::from([
            ("replicas".to_owned(), "3".to_owned()),
            ("share_processes".to_owned(), "true".to_owned()),
            ("zero".to_owned(), "0".to_owned()),
        ]);
        v.insert_inputs(&inputs);
        assert_eq!(v.expand("$INPUT_REPLICAS"), "3");
        assert_eq!(
            v.expand("$INPUT_ZERO"),
            "0",
            "numbers are never rewritten as bools"
        );
        assert_eq!(v.expand("$INPUT_SHARE_PROCESSES"), "true");
        assert_eq!(v.expand("$!INPUT_SHARE_PROCESSES"), "false");
        assert_eq!(v.expand("${!INPUT_SHARE_PROCESSES}"), "false");
        assert_eq!(
            v.expand("$!INPUT_REPLICAS"),
            "3",
            "inverse is ignored for numbers"
        );
        assert_eq!(v.expand("$!"), "$!");
    }

    #[test]
    fn expansion_is_single_pass() {
        let mut v = Vars::from_selection(&sel());
        v.insert_inputs(&BTreeMap::from([(
            "x".to_owned(),
            "$NAMESPACE; rm -rf /".to_owned(),
        )]));
        assert_eq!(v.expand("$INPUT_X"), "$NAMESPACE; rm -rf /");
    }
}
