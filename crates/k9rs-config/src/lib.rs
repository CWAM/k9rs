//! k9rs configuration: serde models of the k9s formats, k9rs's own config,
//! platform paths, JSON Schema generation and the first-run k9s import
//! (ADR-0005).
//!
//! - [`k9s`]: typed models of every k9s file format.
//! - [`k9rs`]: [`K9rsConfig`] and its layering (defaults < file < env < CLI).
//! - [`import`]: discovery of k9s config and kubeconfigs, import plan/apply, `import.lock`.
//! - [`parse`]: YAML loading with miette diagnostics and unknown-field warnings.
//! - [`paths`]: the one owner of "where do files live".
//! - [`state`]: `state.yaml`; [`migrate`]: moving files from older layouts.

#![expect(
    clippy::result_large_err,
    clippy::struct_excessive_bools,
    reason = "config structs mirror bool-heavy k9s files; errors carry source text for miette snippets (cold path)"
)]

pub mod import;
pub mod k9rs;
pub mod k9s;
pub mod kubectl;
pub mod migrate;
pub mod parse;
pub mod paths;
pub mod state;

pub use k9rs::{
    CONFIG_FILE, CliOverrides, Config, K9rsConfig, K9rsSection, LoadOutcome, UserFiles,
    configured_read_only, load_context_config, load_context_file, load_skin, read_only_mode,
};
pub use parse::{ConfigError, Loaded, Warning, load_file, parse_keymap, parse_str};
pub use paths::{Env, Os};

/// JSON Schema of [`K9rsConfig`] (what `config.yaml` accepts).
pub fn config_schema() -> schemars::Schema {
    schemars::schema_for!(K9rsConfig)
}

/// All schemas worth publishing, as `(file name, schema)` pairs for `cargo xtask schema`.
pub fn all_schemas() -> Vec<(&'static str, schemars::Schema)> {
    use schemars::schema_for;
    vec![
        ("k9rs-config.schema.json", config_schema()),
        ("k9s-config.schema.json", schema_for!(k9s::K9sFile)),
        (
            "k9s-context.schema.json",
            schema_for!(k9s::ContextConfigFile),
        ),
        ("k9s-aliases.schema.json", schema_for!(k9s::Aliases)),
        ("k9s-hotkeys.schema.json", schema_for!(k9s::HotKeys)),
        ("k9rs-keymap.schema.json", schema_for!(k9s::KeymapFile)),
        ("k9s-views.schema.json", schema_for!(k9s::Views)),
        ("k9s-plugins.schema.json", schema_for!(k9s::Plugins)),
        ("k9s-jumps.schema.json", schema_for!(k9s::Jumps)),
        ("k9s-skin.schema.json", schema_for!(k9s::SkinFile)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kubeconfig_precedence_is_kubectls() {
        let c = parse("k9rs:\n  kubeconfigs: [/imported]\n");
        let env = Env::new(Os::Linux, "/h");
        assert_eq!(c.kubeconfig_files(&env, false), ["/imported"]);
        let set = env.clone().with_var("KUBECONFIG", "/staging");
        assert!(
            c.kubeconfig_files(&set, false).is_empty(),
            "$KUBECONFIG wins"
        );
        assert_eq!(
            c.kubeconfig_files(&set, true),
            ["/imported"],
            "--kubeconfig wins"
        );
        assert_eq!(
            c.kubeconfig_files(&env.with_var("KUBECONFIG", ""), false),
            ["/imported"]
        );
    }

    #[test]
    fn a_broken_file_is_marked_as_skipped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), "k9s: [").unwrap();
        let loaded = K9rsConfig::load_dir(Some(dir.path()));
        assert!(loaded.warnings[0].skipped, "{:?}", loaded.warnings);
    }

    fn parse(yaml: &str) -> K9rsConfig {
        parse_str::<K9rsConfig>("config.yaml", yaml).unwrap().value
    }

    #[test]
    fn every_field_is_optional_and_k9s_fields_deref() {
        assert_eq!(parse("{}"), K9rsConfig::default());
        let c = parse("k9s:\n  readOnly: true\nk9rs:\n  fps: 60\n");
        assert!(c.read_only);
        assert_eq!(c.k9rs.fps, 60);
    }
}
