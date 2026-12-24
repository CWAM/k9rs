//! `kubectl explain`: the schema of a kind, read from the `OpenAPI` v3 document
//! of its group version.
//!
//! [`Schema`] reads the document lazily: a schema refers to others by name
//! and some refer to themselves (`JSONSchemaProps`), so nothing is expanded
//! before it is asked for.

use std::sync::Arc;

use serde_json::Value;

/// Levels [`Schema::search`] goes down.
const SEARCH_DEPTH: usize = 16;
/// Most matches [`Schema::search`] returns.
const SEARCH_LIMIT: usize = 500;
/// `[]`, map and `$ref` wrappers unwrapped before giving up (a schema that
/// refers to itself).
const UNWRAP_LIMIT: usize = 16;

/// One field of an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// JSON name.
    pub name: String,
    /// kubectl-style type: `string`, `[]Container`, `map[string]string`.
    pub type_name: String,
    /// Named in the parent's `required` list.
    pub required: bool,
    /// The documentation, possibly empty.
    pub description: String,
    /// Allowed values, empty if not an enumeration.
    pub enum_values: Vec<String>,
    /// The default value as JSON text.
    pub default: Option<String>,
    /// Whether it has fields of its own.
    pub expandable: bool,
}

/// The schema of one kind.
#[derive(Debug, Clone)]
pub struct Schema {
    doc: Arc<Value>,
    /// Name of the kind's schema in `components.schemas`.
    root: String,
}

/// A schema with its `$ref` followed.
#[derive(Clone, Copy)]
struct Resolved<'a> {
    /// The schema as written where it is used.
    site: &'a Value,
    /// What it refers to (`site` itself without a reference).
    target: &'a Value,
    /// Short name of the referred schema.
    name: Option<&'a str>,
}

impl<'a> Resolved<'a> {
    fn get(&self, key: &str) -> Option<&'a Value> {
        self.site.get(key).or_else(|| self.target.get(key))
    }

    fn text(&self, key: &str) -> &'a str {
        self.get(key).and_then(Value::as_str).unwrap_or_default()
    }
}

impl Schema {
    /// The schema of `kind` in `doc`, the `OpenAPI` v3 document of
    /// `group`/`version`. `None` if the document does not describe it.
    #[must_use]
    pub fn for_kind(doc: Arc<Value>, group: &str, version: &str, kind: &str) -> Option<Self> {
        let is = |gvk: &Value| {
            let at = |k: &str| gvk.get(k).and_then(Value::as_str).unwrap_or_default();
            at("group") == group && at("version") == version && at("kind") == kind
        };
        let root = doc
            .pointer("/components/schemas")?
            .as_object()?
            .iter()
            .find(|(_, s)| {
                s.get("x-kubernetes-group-version-kind")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(is))
            })?
            .0
            .clone();
        Some(Self { doc, root })
    }

    fn component(&self, name: &str) -> Option<&Value> {
        self.doc.get("components")?.get("schemas")?.get(name)
    }

    fn resolve<'a>(&'a self, site: &'a Value) -> Resolved<'a> {
        let reference = site
            .get("$ref")
            .or_else(|| site.get("allOf")?.get(0)?.get("$ref"))
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/components/schemas/"));
        match reference.and_then(|r| Some((r, self.component(r)?))) {
            Some((full, target)) => Resolved {
                site,
                target,
                name: Some(full.rsplit('.').next().unwrap_or(full)),
            },
            None => Resolved {
                site,
                target: site,
                name: None,
            },
        }
    }

    /// What `[]` and `map[string]` wrap, down to the object with the fields.
    fn element<'a>(&'a self, mut at: Resolved<'a>) -> Resolved<'a> {
        for _ in 0..UNWRAP_LIMIT {
            let inner = at.target.get("items").or_else(|| {
                at.target
                    .get("additionalProperties")
                    .filter(|p| p.is_object() && at.target.get("properties").is_none())
            });
            match inner {
                Some(inner) => at = self.resolve(inner),
                None => break,
            }
        }
        at
    }

    fn type_name(&self, at: Resolved<'_>, depth: usize) -> String {
        if let Some(name) = at.name {
            return name.to_owned();
        }
        if depth < UNWRAP_LIMIT {
            if let Some(items) = at.target.get("items") {
                return format!("[]{}", self.type_name(self.resolve(items), depth + 1));
            }
            if let Some(values) = at.target.get("additionalProperties")
                && values.is_object()
                && at.target.get("properties").is_none()
            {
                return format!(
                    "map[string]{}",
                    self.type_name(self.resolve(values), depth + 1)
                );
            }
        }
        if at.target.get("x-kubernetes-int-or-string") == Some(&Value::Bool(true)) {
            return "IntOrString".to_owned();
        }
        match at.text("type") {
            "" | "object" => "Object".to_owned(),
            other => other.to_owned(),
        }
    }

    fn properties(at: Resolved<'_>) -> impl Iterator<Item = (&String, &Value)> {
        at.target
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
    }

    fn field(&self, parent: Resolved<'_>, name: &str, site: &Value) -> Field {
        let at = self.resolve(site);
        let element = self.element(at);
        let required = parent
            .target
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|r| r.iter().any(|v| v.as_str() == Some(name)));
        // `default: {}` is how every embedded object is written.
        let default = at
            .get("default")
            .filter(|d| d.as_object().is_none_or(|o| !o.is_empty()))
            .map(Value::to_string);
        let enum_values = element
            .get("enum")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect();
        Field {
            name: name.to_owned(),
            type_name: self.type_name(at, 0),
            required,
            description: at.text("description").to_owned(),
            enum_values,
            default,
            expandable: Self::properties(element).next().is_some(),
        }
    }

    /// The object at `path` below the kind (`[]` and map levels are implied,
    /// as in `kubectl explain pods.spec.containers.image`).
    fn object(&self, path: &[String]) -> Option<Resolved<'_>> {
        let mut at = self.resolve(self.component(&self.root)?);
        for part in path {
            let (_, site) = Self::properties(self.element(at)).find(|(n, _)| *n == part)?;
            at = self.resolve(site);
        }
        Some(at)
    }

    /// The type and documentation of the field at `path` (the kind itself for
    /// an empty path). `None` if there is no such field.
    #[must_use]
    pub fn describe(&self, path: &[String]) -> Option<(String, String)> {
        let at = self.object(path)?;
        let type_name = if path.is_empty() {
            "Object".to_owned()
        } else {
            self.type_name(at, 0)
        };
        let own = at.text("description");
        let about = if own.is_empty() {
            self.element(at).text("description")
        } else {
            own
        };
        Some((type_name, about.to_owned()))
    }

    /// The fields of the object at `path`, by name. Empty for scalars and
    /// unknown paths.
    #[must_use]
    pub fn fields(&self, path: &[String]) -> Vec<Field> {
        let Some(at) = self.object(path) else {
            return Vec::new();
        };
        let object = self.element(at);
        let mut fields: Vec<Field> = Self::properties(object)
            .map(|(name, site)| self.field(object, name, site))
            .collect();
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        fields
    }

    /// Fields below `path` whose name contains `needle` (any case), nearest
    /// first, each with its path from the kind. A schema is not entered again
    /// below itself.
    #[must_use]
    pub fn search(&self, path: &[String], needle: &str) -> Vec<(Vec<String>, Field)> {
        let needle = needle.to_lowercase();
        let mut found = Vec::new();
        let Some(start) = self.object(path) else {
            return found;
        };
        let mut queue = std::collections::VecDeque::new();
        queue.push_back((path.to_vec(), self.element(start), Vec::<&str>::new()));
        while let Some((at, object, mut above)) = queue.pop_front() {
            above.extend(object.name);
            let mut names: Vec<_> = Self::properties(object).collect();
            names.sort_by_key(|(n, _)| *n);
            for (name, site) in names {
                let mut below = at.clone();
                below.push(name.clone());
                if name.to_lowercase().contains(&needle) {
                    if found.len() == SEARCH_LIMIT {
                        return found;
                    }
                    found.push((below.clone(), self.field(object, name, site)));
                }
                let next = self.element(self.resolve(site));
                let recursive = next.name.is_some_and(|n| above.contains(&n));
                if !recursive && below.len() < path.len() + SEARCH_DEPTH {
                    queue.push_back((below, next, above.clone()));
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Schema {
        let doc = json!({"components": {"schemas": {
            "io.example.v1.Widget": {
                "description": "A widget.",
                "x-kubernetes-group-version-kind": [{"group": "g", "version": "v1", "kind": "Widget"}],
                "properties": {"spec": {"default": {}, "description": "What to do.",
                    "allOf": [{"$ref": "#/components/schemas/io.example.v1.WidgetSpec"}]}}},
            "io.example.v1.WidgetSpec": {
                "required": ["size"],
                "properties": {
                    "size": {"type": "integer", "default": 1},
                    "color": {"type": "string", "enum": ["red", "blue"]},
                    "parts": {"type": "array", "items": {"$ref": "#/components/schemas/io.example.v1.Part"}},
                    "labels": {"type": "object", "additionalProperties": {"type": "string"}},
                    "port": {"x-kubernetes-int-or-string": true}
                }},
            "io.example.v1.Part": {
                "description": "A part, made of parts.",
                "properties": {"name": {"type": "string"},
                    "sub": {"type": "array", "items": {"$ref": "#/components/schemas/io.example.v1.Part"}}}}
        }}});
        Schema::for_kind(Arc::new(doc), "g", "v1", "Widget").expect("schema")
    }

    fn path(p: &str) -> Vec<String> {
        p.split('.')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn fields_have_kubectl_types_and_details() {
        let s = schema();
        let spec: Vec<_> = s
            .fields(&path("spec"))
            .into_iter()
            .map(|f| (f.name, f.type_name, f.required, f.expandable))
            .collect();
        let row = |n: &str, t: &str, r, e| (n.to_owned(), t.to_owned(), r, e);
        assert_eq!(
            spec,
            [
                row("color", "string", false, false),
                row("labels", "map[string]string", false, false),
                row("parts", "[]Part", false, true),
                row("port", "IntOrString", false, false),
                row("size", "integer", true, false),
            ]
        );
        let f = s.fields(&path("spec"));
        assert_eq!(f[0].enum_values, ["red", "blue"]);
        assert_eq!(f[4].default.as_deref(), Some("1"));
        let top = &s.fields(&[])[0];
        assert_eq!(
            (top.type_name.as_str(), &top.default),
            ("WidgetSpec", &None)
        );
        assert_eq!(top.description, "What to do.");
    }

    #[test]
    fn arrays_are_entered_and_recursion_ends() {
        let s = schema();
        let deep = s.fields(&path("spec.parts.sub.sub"));
        assert_eq!(deep.len(), 2);
        assert_eq!(
            s.describe(&path("spec.parts")),
            Some(("[]Part".to_owned(), "A part, made of parts.".to_owned()))
        );
        assert_eq!(s.describe(&path("spec.nope")), None);
        let found: Vec<String> = s
            .search(&[], "NAM")
            .into_iter()
            .map(|(p, _)| p.join("."))
            .collect();
        assert_eq!(found, ["spec.parts.name"]);
    }

    #[test]
    fn other_kinds_are_not_found() {
        let doc = Arc::new(json!({"components": {"schemas": {}}}));
        assert!(Schema::for_kind(doc, "", "v1", "Pod").is_none());
    }
}
