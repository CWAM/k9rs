//! k9rs configuration: serde types, JSON Schema generation and platform paths.
//!
//! Loaders for k9s-compatible files and first-run import are added in Phase 1
//! (ADR-0005). The one owner of "where do files live" is [`paths`].

pub mod paths;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Top-level `config.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// UI settings.
    pub ui: UiConfig,
    /// Refuse every mutating action.
    pub read_only: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { ui: UiConfig::default(), read_only: false }
    }
}

/// UI section of the config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    /// Skin name (file in the skins dir, without extension).
    pub skin: String,
    /// Hide the header.
    pub no_header: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { skin: "default".to_owned(), no_header: false }
    }
}

/// Parse a config document from YAML.
pub fn parse_config(yaml: &str) -> Result<Config, ConfigError> {
    serde_saphyr::from_str(yaml).map_err(|e| ConfigError::Parse(e.to_string()))
}

/// JSON Schema of [`Config`], for `xtask schema`.
pub fn config_schema() -> schemars::Schema {
    schemars::schema_for!(Config)
}

/// Errors loading configuration.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
pub enum ConfigError {
    /// The YAML could not be parsed or did not match the schema.
    #[error("invalid config: {0}")]
    #[diagnostic(code(k9rs::config::parse))]
    Parse(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_yaml_is_default() {
        assert_eq!(parse_config("{}").unwrap(), Config::default());
    }

    #[test]
    fn parses_fields() {
        let c = parse_config("read_only: true\n").unwrap();
        assert!(c.read_only);
    }

    #[test]
    fn unknown_fields_rejected() {
        assert!(parse_config("bogus: 1").is_err());
    }

    #[test]
    fn schema_has_properties() {
        let v = serde_json_value(&config_schema());
        assert!(v.contains("read_only"));
    }

    fn serde_json_value(s: &schemars::Schema) -> String {
        s.as_value().to_string()
    }
}
