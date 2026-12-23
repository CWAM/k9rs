//! `aliases.yaml`, `hotkeys.yaml`, `views.yaml`, `plugins.yaml`, `jumps.yaml`.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A YAML scalar read as a string (k9s plugin `args` and input `default`s
/// accept strings, numbers and booleans).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Scalar(pub String);

impl Scalar {
    /// The scalar as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Serialize for Scalar {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Scalar;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string, number or boolean")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Scalar, E> {
                Ok(Scalar(v.to_owned()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Scalar, E> {
                Ok(Scalar(v))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
        }
        d.deserialize_any(V)
    }
}

impl JsonSchema for Scalar {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Scalar".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": ["string", "number", "boolean"] })
    }
}

/// Kind of a plugin input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PluginInputType {
    /// Free text.
    #[default]
    String,
    /// Number.
    Number,
    /// Boolean.
    Bool,
    /// One of `options`.
    Dropdown,
}

/// A prompted plugin input.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PluginInput {
    /// Variable name.
    pub name: String,
    /// Prompt label.
    pub label: String,
    /// Input kind.
    #[serde(rename = "type")]
    pub kind: PluginInputType,
    /// Must be provided.
    pub required: bool,
    /// Default value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Scalar>,
    /// Options for `dropdown`.
    pub options: Vec<String>,
}

/// One plugin definition.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Plugin {
    /// Key binding, e.g. `Shift-L`.
    pub short_cut: String,
    /// Override a built-in binding.
    #[serde(rename = "override")]
    pub override_: bool,
    /// Help text.
    pub description: String,
    /// Resource aliases the plugin applies to (`all`, `po`, ...).
    pub scopes: Vec<String>,
    /// Executable.
    pub command: String,
    /// Arguments (`$VARS` are expanded at run time).
    pub args: Vec<Scalar>,
    /// Run in the background.
    pub background: bool,
    /// Ask before running (`None` ⇒ ask iff there are inputs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<bool>,
    /// Mark as dangerous (extra confirmation, hidden in read-only mode).
    pub dangerous: bool,
    /// Replace the screen with the command output.
    pub overwrite_output: bool,
    /// Pipe stages.
    pub pipes: Vec<String>,
    /// Prompted inputs.
    pub inputs: Vec<PluginInput>,
}

impl Plugin {
    /// Whether the user must confirm before running (k9s `ShouldConfirm`).
    pub fn should_confirm(&self) -> bool {
        self.confirm.unwrap_or(!self.inputs.is_empty())
    }
}

/// `plugins.yaml`, in any of the three shapes k9s accepts: `plugins: {name: ..}`,
/// a bare `{name: ..}` map (snippet files) or a single bare plugin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, JsonSchema)]
pub struct Plugins {
    /// Plugins by name.
    pub plugins: BTreeMap<String, Plugin>,
}

impl<'de> Deserialize<'de> for Plugins {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_map(PluginsVisitor)
    }
}

/// Names of [`Plugin`] fields, used to tell a bare plugin from a name → plugin map.
const PLUGIN_KEYS: &[&str] = &[
    "shortCut",
    "override",
    "description",
    "scopes",
    "command",
    "args",
    "background",
    "confirm",
    "dangerous",
    "overwriteOutput",
    "pipes",
    "inputs",
];

struct PluginsVisitor;

/// A `MapAccess` that replays an already-consumed first key.
struct Replay<A> {
    first: Option<String>,
    inner: A,
}

impl<'de, A: de::MapAccess<'de>> de::MapAccess<'de> for Replay<A> {
    type Error = A::Error;
    fn next_key_seed<K: de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        match self.first.take() {
            Some(k) => seed
                .deserialize(de::value::StringDeserializer::<A::Error>::new(k))
                .map(Some),
            None => self.inner.next_key_seed(seed),
        }
    }
    fn next_value_seed<V: de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, A::Error> {
        self.inner.next_value_seed(seed)
    }
}

impl<'de> Visitor<'de> for PluginsVisitor {
    type Value = Plugins;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a plugins mapping (`plugins:`, a name → plugin map, or a single plugin)")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Plugins, E> {
        Ok(Plugins::default())
    }

    fn visit_none<E: de::Error>(self) -> Result<Plugins, E> {
        Ok(Plugins::default())
    }

    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Plugins, A::Error> {
        let mut plugins = BTreeMap::new();
        let Some(first) = map.next_key::<String>()? else {
            return Ok(Plugins::default());
        };
        if PLUGIN_KEYS.contains(&first.as_str()) {
            // A single bare plugin (snippet file).
            let p = Plugin::deserialize(de::value::MapAccessDeserializer::new(Replay {
                first: Some(first),
                inner: map,
            }))?;
            plugins.insert(String::new(), p);
            return Ok(Plugins { plugins });
        }
        let mut key = Some(first);
        while let Some(k) = key {
            if k == "plugins" {
                let inner: Option<BTreeMap<String, Plugin>> = map.next_value()?;
                plugins.extend(inner.unwrap_or_default());
            } else {
                let p: Option<Plugin> = map.next_value()?;
                plugins.insert(k, p.unwrap_or_default());
            }
            key = map.next_key::<String>()?;
        }
        Ok(Plugins { plugins })
    }
}

/// `aliases.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Aliases {
    /// Alias → GVR (`dp: apps/v1/deployments`).
    pub aliases: BTreeMap<String, String>,
}

/// `hotkeys.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HotKeys {
    /// Hot keys by name.
    #[serde(rename = "hotKeys")]
    pub hot_keys: BTreeMap<String, HotKey>,
}

/// One hot key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct HotKey {
    /// Key binding.
    pub short_cut: String,
    /// Override a built-in binding.
    #[serde(rename = "override")]
    pub override_: bool,
    /// Help text.
    pub description: String,
    /// Command to run (`:pods`, ...).
    pub command: String,
    /// Keep the navigation history.
    pub keep_history: bool,
}

/// `keymap.yaml` (k9rs only): move or unbind built-in actions. Keys are
/// `ctrl-d`, `shift-f`, `alt-x`, `g g`, …; action ids are listed in
/// `docs/KEYBINDINGS.md`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct KeymapFile {
    /// Keys that work everywhere. An action of a narrower scope listed here
    /// is moved in every scope that has it.
    pub global: BTreeMap<String, Option<KeyList>>,
    /// Resource tables.
    pub table: BTreeMap<String, Option<KeyList>>,
    /// YAML, describe and other text views.
    pub detail: BTreeMap<String, Option<KeyList>>,
    /// Log views.
    pub logs: BTreeMap<String, Option<KeyList>>,
    /// The `:xray` tree.
    pub xray: BTreeMap<String, Option<KeyList>>,
    /// `:pulses` and `:capacity`.
    pub panels: BTreeMap<String, Option<KeyList>>,
    /// Actions to take off every key, in every scope.
    pub unbind: Vec<String>,
}

/// One key or a list of keys. `[]` (or `null`) unbinds the action.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum KeyList {
    /// `delete: ctrl-x`
    One(String),
    /// `delete: [ctrl-x, x]`
    Many(Vec<String>),
}

impl KeyList {
    /// The keys as written.
    #[must_use]
    pub fn keys(&self) -> &[String] {
        match self {
            Self::One(k) => std::slice::from_ref(k),
            Self::Many(k) => k,
        }
    }
}

/// A key as written: the digit keys need no quotes.
struct KeyText(String);

impl<'de> Deserialize<'de> for KeyText {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match KeyList::deserialize(d)? {
            KeyList::One(k) => Ok(Self(k)),
            KeyList::Many(_) => Err(de::Error::custom("expected one key")),
        }
    }
}

impl<'de> Deserialize<'de> for KeyList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = KeyList;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a key or a list of keys")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<KeyList, E> {
                Ok(KeyList::One(v.to_owned()))
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<KeyList, E> {
                Ok(KeyList::One(v.to_string()))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<KeyList, E> {
                Ok(KeyList::One(v.to_string()))
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<KeyList, A::Error> {
                let mut keys = Vec::new();
                while let Some(KeyText(k)) = seq.next_element()? {
                    keys.push(k);
                }
                Ok(KeyList::Many(keys))
            }
        }
        d.deserialize_any(V)
    }
}

/// `views.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Views {
    /// Settings keyed by full GVR, optionally suffixed `@namespace-pattern`.
    pub views: BTreeMap<String, ViewSetting>,
}

/// Columns and sort of one custom view.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct ViewSetting {
    /// Column specs, see [`ColumnSpec`].
    pub columns: Vec<String>,
    /// `NAME:asc|desc`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sort_column: String,
}

impl Views {
    /// Settings for exactly `gvr` (full-key match, never a prefix; ADR-0005 / #4465).
    pub fn get_exact(&self, gvr: &str) -> Option<&ViewSetting> {
        self.views.get(gvr)
    }
}

/// Split a views key `group/version/resource[@namespace-pattern]`.
pub fn split_view_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once('@') {
        Some((gvr, ns)) => (gvr, Some(ns)),
        None => (key, None),
    }
}

/// Horizontal alignment of a column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    /// Left (default).
    #[default]
    Left,
    /// Right.
    Right,
}

/// A parsed custom column `NAME[:jsonpath][|TNWSLRH]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnSpec {
    /// Header name.
    pub name: String,
    /// Optional JSONPath-like expression (as written, after the first `:`).
    pub expr: Option<String>,
    /// Alignment.
    pub align: Align,
    /// Time/age column (`T`).
    pub time: bool,
    /// Numeric column (`N`).
    pub number: bool,
    /// Only in wide mode (`W`).
    pub wide: bool,
    /// Always visible (`S`).
    pub show: bool,
    /// Hidden (`H`).
    pub hide: bool,
}

impl ColumnSpec {
    /// Parse a column spec with the same grammar as k9s
    /// (`^([\w\s%/-]+):?(.*?)(?:\|([NTWSLRH]{0,3}))?$`).
    pub fn parse(s: &str) -> Result<Self, String> {
        let bad = || format!("invalid column definition {s:?}");
        let name_end = s
            .find(|c: char| {
                !(c.is_alphanumeric() || c == '_' || c.is_whitespace() || "%/-".contains(c))
            })
            .unwrap_or(s.len());
        let name = &s[..name_end];
        if name.is_empty() {
            return Err(bad());
        }
        let mut rest = &s[name_end..];
        let mut flags = "";
        if let Some(i) = rest.rfind('|') {
            let f = &rest[i + 1..];
            if f.len() <= 3 && f.chars().all(|c| "NTWSLRH".contains(c)) {
                flags = f;
                rest = &rest[..i];
            }
        }
        let expr = match rest.strip_prefix(':') {
            Some(e) if !e.is_empty() => Some(e.to_owned()),
            Some(_) => None,
            None if rest.is_empty() => None,
            None => return Err(bad()),
        };
        let mut c = Self {
            name: name.to_owned(),
            expr,
            ..Self::default()
        };
        for f in flags.chars() {
            match f {
                'N' => c.number = true,
                'T' => c.time = true,
                'W' => c.wide = true,
                'S' => c.show = true,
                'H' => c.hide = true,
                'L' => c.align = Align::Left,
                'R' => c.align = Align::Right,
                _ => {}
            }
        }
        Ok(c)
    }
}

/// `jumps.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Jumps {
    /// Jump rules by source resource.
    pub jumps: BTreeMap<String, Jump>,
}

/// One jump rule.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Jump {
    /// Target resource, e.g. `mygroup.io/v1/patchjobs`.
    #[serde(rename = "targetGVR")]
    pub target_gvr: String,
    /// Label selector (Go-template).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label_selector: String,
    /// Field selector (Go-template).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub field_selector: String,
    /// Empty = source namespace, `all`, or a namespace.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target_namespace: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_specs() {
        let c = ColumnSpec::parse("NAMESPACE|WR").unwrap();
        assert!(c.wide && c.align == Align::Right && c.expr.is_none());
        let c = ColumnSpec::parse("IMG:.spec.containers[0].image|S").unwrap();
        assert_eq!(c.name, "IMG");
        assert_eq!(c.expr.as_deref(), Some(".spec.containers[0].image"));
        assert!(c.show);
        assert!(ColumnSpec::parse("").is_err());
        assert!(ColumnSpec::parse(":.x").is_err());
    }

    #[test]
    fn view_keys_are_exact() {
        let v: Views = serde_saphyr::from_str("views:\n  v1/pods:\n    columns: [A]\n").unwrap();
        assert!(v.get_exact("v1/pods").is_some());
        assert!(v.get_exact("v1/pod").is_none());
        assert_eq!(split_view_key("v1/pods@ns*"), ("v1/pods", Some("ns*")));
    }

    #[test]
    fn plugin_shapes() {
        let p: Plugins =
            serde_saphyr::from_str("plugins:\n  a: {shortCut: x, command: c}\n").unwrap();
        assert_eq!(p.plugins.len(), 1);
        let p: Plugins =
            serde_saphyr::from_str("a: {shortCut: x, command: c}\nb: {command: d}\n").unwrap();
        assert_eq!(p.plugins.len(), 2);
        let p: Plugins =
            serde_saphyr::from_str("shortCut: n\ncommand: c\nargs: [1, a, true]\n").unwrap();
        assert_eq!(p.plugins[""].args.len(), 3);
    }
}
