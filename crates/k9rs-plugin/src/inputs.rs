//! Prompted plugin inputs: definitions, defaults and validation (k9s `PluginInput`).

use std::collections::{BTreeMap, BTreeSet};

use k9rs_config::k9s::{Plugin, PluginInput, PluginInputType};

/// Kind of a prompted input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputKind {
    /// Free text.
    String,
    /// A number; validated with float parsing.
    Number,
    /// A checkbox; always has a value of `true` or `false`.
    Bool,
    /// One of `options`.
    Dropdown {
        /// Allowed values.
        options: Vec<String>,
    },
}

/// One input the UI must prompt for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputSpec {
    /// Name as written in the plugin file.
    pub name: String,
    /// Prompt label (falls back to `name`).
    pub label: String,
    /// Input kind.
    pub kind: InputKind,
    /// Whether a value must be supplied (booleans always have one).
    pub required: bool,
    /// Default value, if any.
    pub default: Option<String>,
}

impl InputSpec {
    /// The variable this input is exposed as, `INPUT_<NAME>`.
    pub fn env_key(&self) -> String {
        format!("INPUT_{}", self.name.to_ascii_uppercase())
    }
}

/// Every input a plugin declares, in file order. The UI prompts for all of them.
pub fn required_inputs(plugin: &Plugin) -> Vec<InputSpec> {
    plugin
        .inputs
        .iter()
        .map(|i| InputSpec {
            name: i.name.clone(),
            label: if i.label.is_empty() {
                i.name.clone()
            } else {
                i.label.clone()
            },
            kind: match i.kind {
                PluginInputType::String => InputKind::String,
                PluginInputType::Number => InputKind::Number,
                PluginInputType::Bool => InputKind::Bool,
                PluginInputType::Dropdown => InputKind::Dropdown {
                    options: i.options.clone(),
                },
            },
            required: i.required,
            default: non_empty_default(i),
        })
        .collect()
}

fn non_empty_default(i: &PluginInput) -> Option<String> {
    i.default
        .as_ref()
        .map(|d| d.0.clone())
        .filter(|d| !d.is_empty())
}

/// A value the user supplied that does not fit its input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InputError {
    /// A required input has no value.
    #[error("input {0:?} is required")]
    Missing(String),
    /// A number input holds something that is not a number.
    #[error("input {name:?} must be a number, got {value:?}")]
    NotNumber {
        /// Input name.
        name: String,
        /// Rejected value.
        value: String,
    },
    /// A bool input holds something other than `true`/`false`.
    #[error("input {name:?} must be true or false, got {value:?}")]
    NotBool {
        /// Input name.
        name: String,
        /// Rejected value.
        value: String,
    },
    /// A dropdown value is not one of its options.
    #[error("input {name:?}: {value:?} is not one of the options")]
    NotOption {
        /// Input name.
        name: String,
        /// Rejected value.
        value: String,
    },
}

/// Check supplied `values` against `specs`, applying defaults.
///
/// Returns values keyed by input name. Like k9s, an optional input with no
/// value is omitted, so references to it stay unexpanded.
///
/// # Errors
///
/// Returns every [`InputError`] found, not just the first.
pub fn validate_inputs(
    specs: &[InputSpec],
    values: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, Vec<InputError>> {
    let mut out = BTreeMap::new();
    let mut errors = Vec::new();
    for spec in specs {
        let supplied = values
            .get(&spec.name)
            .cloned()
            .or_else(|| spec.default.clone());
        let value = match (&spec.kind, supplied) {
            (InputKind::Bool, v) => {
                let v = v.unwrap_or_else(|| "false".to_owned());
                if v != "true" && v != "false" {
                    errors.push(InputError::NotBool {
                        name: spec.name.clone(),
                        value: v,
                    });
                    continue;
                }
                v
            }
            (_, None) => {
                if spec.required {
                    errors.push(InputError::Missing(spec.name.clone()));
                }
                continue;
            }
            (_, Some(v)) if v.is_empty() => {
                if spec.required {
                    errors.push(InputError::Missing(spec.name.clone()));
                }
                continue;
            }
            (InputKind::Number, Some(v)) => {
                if v.parse::<f64>().is_err() {
                    errors.push(InputError::NotNumber {
                        name: spec.name.clone(),
                        value: v,
                    });
                    continue;
                }
                v
            }
            (InputKind::Dropdown { options }, Some(v)) => {
                if !options.contains(&v) {
                    errors.push(InputError::NotOption {
                        name: spec.name.clone(),
                        value: v,
                    });
                    continue;
                }
                v
            }
            (InputKind::String, Some(v)) => v,
        };
        out.insert(spec.name.clone(), value);
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// Check a plugin's input definitions the way k9s `Plugin.Validate` does:
/// unique names, and defaults that fit their type.
///
/// # Errors
///
/// Returns a human-readable reason for the first problem found.
pub fn check_definitions(inputs: &[PluginInput]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for input in inputs {
        if !seen.insert(input.name.as_str()) {
            return Err(format!("duplicate input name {:?}", input.name));
        }
        let Some(default) = non_empty_default(input) else {
            continue;
        };
        let bad = match input.kind {
            PluginInputType::Dropdown => !input.options.contains(&default),
            PluginInputType::Bool => default != "true" && default != "false",
            PluginInputType::Number => default.parse::<f64>().is_err(),
            PluginInputType::String => false,
        };
        if bad {
            return Err(format!(
                "default {default:?} for input {:?} is not valid",
                input.name
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, kind: InputKind, required: bool, default: Option<&str>) -> InputSpec {
        InputSpec {
            name: name.into(),
            label: name.into(),
            kind,
            required,
            default: default.map(str::to_owned),
        }
    }

    #[test]
    fn required_string_missing_is_an_error() {
        let s = [spec("who", InputKind::String, true, None)];
        let err = validate_inputs(&s, &BTreeMap::new()).unwrap_err();
        assert_eq!(err, vec![InputError::Missing("who".into())]);
    }

    #[test]
    fn defaults_apply_and_optional_empty_is_omitted() {
        let s = [
            spec("image", InputKind::String, true, Some("busybox")),
            spec("note", InputKind::String, false, None),
            spec("share", InputKind::Bool, true, None),
        ];
        let out = validate_inputs(&s, &BTreeMap::new()).unwrap();
        assert_eq!(out.get("image").map(String::as_str), Some("busybox"));
        assert!(!out.contains_key("note"));
        assert_eq!(out.get("share").map(String::as_str), Some("false"));
    }

    #[test]
    fn number_bool_and_dropdown_are_checked() {
        let s = [
            spec("replicas", InputKind::Number, true, None),
            spec("flag", InputKind::Bool, false, None),
            spec(
                "profile",
                InputKind::Dropdown {
                    options: vec!["a".into(), "b".into()],
                },
                true,
                None,
            ),
        ];
        let vals = BTreeMap::from([
            ("replicas".to_owned(), "two".to_owned()),
            ("flag".to_owned(), "yes".to_owned()),
            ("profile".to_owned(), "c".to_owned()),
        ]);
        let errs = validate_inputs(&s, &vals).unwrap_err();
        assert_eq!(errs.len(), 3, "{errs:?}");
        let ok = BTreeMap::from([
            ("replicas".to_owned(), "-2.5".to_owned()),
            ("flag".to_owned(), "true".to_owned()),
            ("profile".to_owned(), "b".to_owned()),
        ]);
        assert_eq!(validate_inputs(&s, &ok).unwrap().len(), 3);
    }

    #[test]
    fn env_key_is_upper_cased() {
        assert_eq!(
            spec("share_processes", InputKind::Bool, false, None).env_key(),
            "INPUT_SHARE_PROCESSES"
        );
    }

    #[test]
    fn definitions_reject_duplicates_and_bad_defaults() {
        let input = |name: &str, kind, default: Option<&str>, options: Vec<&str>| PluginInput {
            name: name.into(),
            label: String::new(),
            kind,
            required: false,
            default: default.map(|d| k9rs_config::k9s::Scalar(d.into())),
            options: options.into_iter().map(str::to_owned).collect(),
        };
        let dup = [
            input("a", PluginInputType::String, None, vec![]),
            input("a", PluginInputType::String, None, vec![]),
        ];
        assert!(check_definitions(&dup).is_err());
        let bad_dd = [input("d", PluginInputType::Dropdown, Some("z"), vec!["x"])];
        assert!(check_definitions(&bad_dd).is_err());
        let bad_bool = [input("b", PluginInputType::Bool, Some("yes"), vec![])];
        assert!(check_definitions(&bad_bool).is_err());
        let ok = [input("n", PluginInputType::Number, Some("1"), vec![])];
        assert!(check_definitions(&ok).is_ok());
    }
}
