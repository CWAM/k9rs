//! Startup theme selection: terminal colour depth, skin lookup and fallback.
//!
//! Skin precedence: the context's own skin (key `k9s.skin` of its per-context
//! `config.yaml`, see [`k9rs_config::paths::context_config_path`]) beats `ui.skin` from `config.yaml`. A skin is a k9s skin file
//! at `<config dir>/skins/<name>.yaml`. Any problem falls back to the default
//! theme and is reported as a warning for the flash line; a missing *default*
//! (`stock`) skin is not a problem.

use std::path::{Path, PathBuf};

use k9rs_config::k9rs::SkinRule;
use k9rs_config::k9s::ContextConfig;
use k9rs_config::{load_context_config, load_skin};
use k9rs_tui::{ColorMode, Theme};

/// The skin name used when none is configured.
pub const STOCK: &str = "stock";

/// The built-in skin that uses the terminal's own palette.
pub const SYSTEM: &str = "system";

/// The chosen theme.
#[derive(Debug, Clone)]
pub struct ThemeChoice {
    /// Ready to use: already reduced to the terminal's colour depth.
    pub theme: Theme,
    /// Name of the skin that was applied (`None`: built-in default).
    pub skin: Option<String>,
    /// Why the requested skin was not used, for the flash line.
    pub warning: Option<String>,
}

/// What it takes to pick the theme of any context (`:ctx` switches).
#[derive(Debug, Clone)]
pub struct ThemeSource {
    /// Where `skins/` and `clusters/` live.
    pub config_dir: Option<PathBuf>,
    /// `ui.skin`.
    pub config_skin: String,
    /// `config_skin` came from `--skin`: per-context skins do not replace it.
    pub forced: bool,
    /// The terminal's colour depth.
    pub mode: ColorMode,
    /// `ui.invert`.
    pub invert: bool,
    /// `k9rs.skins`.
    pub rules: Vec<SkinRule>,
}

impl ThemeSource {
    /// The theme of `context` on `cluster`.
    pub fn for_context(&self, cluster: &str, context: &str) -> ThemeChoice {
        let dir = self.config_dir.as_deref();
        let mut bad_rule = None;
        let skin = dir
            .filter(|_| !self.forced)
            .and_then(|d| context_skin(d, cluster, context))
            .or_else(|| {
                (!self.forced)
                    .then(|| rule_skin(&self.rules, cluster, context, &mut bad_rule))
                    .flatten()
            });
        let mut choice = load_theme(
            dir,
            &self.config_skin,
            skin.as_deref(),
            ColorMode::TrueColor,
        );
        if self.invert {
            choice.theme = choice.theme.inverted();
        }
        choice.theme = choice.theme.downsampled(self.mode);
        choice.warning = choice.warning.or(bad_rule);
        choice
    }
}

/// The skin of the first rule whose expression is found in `context` or
/// `cluster`; `bad` gets the complaint about an expression that does not parse.
fn rule_skin(
    rules: &[SkinRule],
    cluster: &str,
    context: &str,
    bad: &mut Option<String>,
) -> Option<String> {
    rules
        .iter()
        .find_map(|rule| match regex::Regex::new(&rule.pattern) {
            Ok(re) => (re.is_match(context) || re.is_match(cluster)).then(|| rule.skin.clone()),
            Err(e) => {
                let why = e.to_string();
                let why = why.lines().last().unwrap_or_default();
                *bad = Some(format!("k9rs.skins: match {:?}: {why}", rule.pattern));
                None
            }
        })
}

/// The per-context `config.yaml`, if there is a readable one.
pub fn context_config(config_dir: &Path, cluster: &str, context: &str) -> Option<ContextConfig> {
    load_context_config(config_dir, cluster, context).unwrap_or_else(|e| {
        tracing::warn!("context config: {}", e.summary());
        None
    })
}

/// The per-context skin name, if the context's config file sets one.
pub fn context_skin(config_dir: &Path, cluster: &str, context: &str) -> Option<String> {
    Some(context_config(config_dir, cluster, context)?.skin).filter(|s| !s.is_empty())
}

/// Pick and load the theme. `config_skin` is `ui.skin`; `context_skin` wins.
pub fn load_theme(
    config_dir: Option<&Path>,
    config_skin: &str,
    context_skin: Option<&str>,
    mode: ColorMode,
) -> ThemeChoice {
    let name = context_skin
        .filter(|s| !s.is_empty())
        .or(Some(config_skin).filter(|s| !s.is_empty()));
    let default = |warning| ThemeChoice {
        theme: Theme::default().downsampled(mode),
        skin: None,
        warning,
    };
    let Some(name) = name else {
        return default(None);
    };
    let Some(dir) = config_dir else {
        return default(Some(format!("skin {name:?}: no config directory")));
    };
    // The terminal's own colours, unless a skin file takes the name.
    if name == SYSTEM && !dir.join("skins").join("system.yaml").exists() {
        return ThemeChoice {
            theme: Theme::system().downsampled(mode),
            skin: Some(name.to_owned()),
            warning: None,
        };
    }
    match load_skin(dir, name) {
        Ok(loaded) => {
            for w in &loaded.warnings {
                tracing::warn!("skin {name}: {w:?}");
            }
            ThemeChoice {
                theme: Theme::from_skin(&loaded.value).downsampled(mode),
                skin: Some(name.to_owned()),
                warning: None,
            }
        }
        // Not having a stock skin file is the normal state of affairs.
        Err(_) if name == STOCK && !dir.join("skins").join("stock.yaml").exists() => default(None),
        Err(e) => default(Some(format!("skin {name:?} not applied: {}", e.summary()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    const SKIN: &str =
        "k9s:\n  body:\n    bgColor: '#102030'\n  views:\n    table:\n      fgColor: '#aabbcc'\n";

    fn config_dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("skins")).unwrap();
        std::fs::write(d.path().join("skins/night.yaml"), SKIN).unwrap();
        d
    }

    #[test]
    fn skin_file_in_config_dir_is_loaded() {
        let d = config_dir();
        let c = load_theme(Some(d.path()), "night", None, ColorMode::TrueColor);
        assert_eq!(c.skin.as_deref(), Some("night"));
        assert_eq!(c.warning, None);
        assert_eq!(c.theme.row_ok.fg, Some(Color::Rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(c.theme.row_ok.bg, Some(Color::Rgb(0x10, 0x20, 0x30)));
    }

    #[test]
    fn colours_are_downsampled_to_the_terminal() {
        let d = config_dir();
        let c = load_theme(Some(d.path()), "night", None, ColorMode::Ansi256);
        assert!(matches!(c.theme.row_ok.fg, Some(Color::Indexed(_))));
    }

    #[test]
    fn context_skin_wins_over_config_skin() {
        let d = config_dir();
        std::fs::write(
            d.path().join("skins/other.yaml"),
            "k9s:\n  views:\n    table:\n      fgColor: '#010203'\n",
        )
        .unwrap();
        let c = load_theme(Some(d.path()), "night", Some("other"), ColorMode::TrueColor);
        assert_eq!(c.skin.as_deref(), Some("other"));
        assert_eq!(c.theme.row_ok.fg, Some(Color::Rgb(1, 2, 3)));
    }

    #[test]
    fn context_config_file_names_its_skin() {
        let d = config_dir();
        let p = d.path().join("clusters/eks/prod");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(
            p.join("config.yaml"),
            "k9s:\n  cluster: eks\n  skin: night\n",
        )
        .unwrap();
        assert_eq!(
            context_skin(d.path(), "eks", "prod").as_deref(),
            Some("night")
        );
        assert_eq!(context_skin(d.path(), "eks", "dev"), None);
    }

    #[test]
    fn an_imported_context_skin_is_applied() {
        use k9rs_config::{Env, Os, import};

        let home = tempfile::tempdir().unwrap();
        let write = |rel: &str, text: &str| {
            let p = home.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        write(".config/k9s/skins/night.yaml", SKIN);
        // A context whose name is not a valid file name, stored the k9s way.
        write(
            ".local/share/k9s/clusters/arn-eks-cluster-a/prod-admin/config.yaml",
            "k9s:\n  skin: night\n",
        );
        let env = Env::new(Os::Linux, home.path());
        let plan = import::plan_import(&import::discover(&env));
        let report = import::apply_import(&plan, &plan.default_selection());
        assert!(report.failed.is_empty(), "{:?}", report.failed);

        let source = ThemeSource {
            config_dir: k9rs_config::paths::config_dir_in(&env),
            config_skin: String::new(),
            forced: false,
            mode: ColorMode::TrueColor,
            invert: false,
            rules: Vec::new(),
        };
        let c = source.for_context("arn:eks:cluster/a", "prod:admin");
        assert_eq!(c.skin.as_deref(), Some("night"), "{:?}", c.warning);
        assert_eq!(c.theme.row_ok.fg, Some(Color::Rgb(0xaa, 0xbb, 0xcc)));
    }

    #[test]
    fn a_rule_picks_the_skin_by_context_or_cluster_name() {
        let d = config_dir();
        let rule = |pattern: &str, skin: &str| SkinRule {
            pattern: pattern.into(),
            skin: skin.into(),
        };
        let mut source = ThemeSource {
            config_dir: Some(d.path().to_owned()),
            config_skin: String::new(),
            forced: false,
            mode: ColorMode::TrueColor,
            invert: false,
            rules: vec![rule("^prod", "night"), rule("lab$", SYSTEM)],
        };
        let skin = |s: &ThemeSource, cluster, context| s.for_context(cluster, context).skin;
        assert_eq!(skin(&source, "c", "prod-eu").as_deref(), Some("night"));
        assert_eq!(skin(&source, "prod", "admin").as_deref(), Some("night"));
        assert_eq!(skin(&source, "c", "my-lab").as_deref(), Some(SYSTEM));
        assert_eq!(skin(&source, "c", "dev"), None);
        source.rules.insert(0, rule("(", "night"));
        let c = source.for_context("c", "dev");
        assert!(c.warning.is_some_and(|w| w.contains("k9rs.skins")));
        source.forced = true;
        assert_eq!(skin(&source, "c", "prod-eu"), None);
    }

    #[test]
    fn missing_or_broken_skin_falls_back_with_a_warning() {
        let d = config_dir();
        let c = load_theme(Some(d.path()), "nope", None, ColorMode::TrueColor);
        assert_eq!(c.skin, None);
        assert!(c.warning.as_deref().unwrap().contains("nope"));
        assert_eq!(c.theme.row_ok, Theme::default().row_ok);
        std::fs::write(d.path().join("skins/bad.yaml"), "k9s: [1, 2\n").unwrap();
        let c = load_theme(Some(d.path()), "bad", None, ColorMode::TrueColor);
        assert!(c.warning.is_some());
    }

    #[test]
    fn unset_and_stock_are_silent() {
        let d = config_dir();
        assert!(
            load_theme(Some(d.path()), "", None, ColorMode::TrueColor)
                .warning
                .is_none()
        );
        assert!(
            load_theme(None, "", None, ColorMode::TrueColor)
                .warning
                .is_none()
        );
        let c = load_theme(Some(d.path()), STOCK, None, ColorMode::TrueColor);
        assert!(c.warning.is_none() && c.skin.is_none());
    }
}
