//! The loaded plugin set: shortcut normalisation, conflict detection, and
//! per-view selection (k9s `pluginActions`).

use std::collections::BTreeSet;

use k9rs_config::k9s::{Plugin, Plugins};

use crate::command::{CommandSpec, build_command, parse_pipe};
use crate::inputs::{InputSpec, check_definitions, required_inputs};
use crate::key::{Shortcut, parse_shortcut};
use crate::scope::{ScopeCtx, scope_matches, scopes_overlap};
use crate::vars::Vars;

/// A problem found while loading plugins. Warnings never stop the others loading.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PluginWarning {
    /// No `shortCut`, or one that cannot be bound. The plugin is not loaded.
    InvalidShortcut {
        /// Plugin name.
        plugin: String,
        /// Reason.
        reason: String,
    },
    /// The shortcut works but k9s itself would reject this spelling.
    NonCanonicalShortcut {
        /// Plugin name.
        plugin: String,
        /// Spelling in the file.
        given: String,
        /// Spelling that is used instead.
        canonical: String,
    },
    /// No `command:`. The plugin is not loaded.
    EmptyCommand {
        /// Plugin name.
        plugin: String,
    },
    /// Bad inputs. The plugin is not loaded.
    InvalidPlugin {
        /// Plugin name.
        plugin: String,
        /// Reason.
        reason: String,
    },
    /// A `pipes:` entry was skipped.
    InvalidPipe {
        /// Plugin name.
        plugin: String,
        /// Reason.
        reason: String,
    },
    /// No `scopes:`, so the plugin never applies to any view.
    NoScopes {
        /// Plugin name.
        plugin: String,
    },
    /// The key clashes with a built-in action and `override` is not set.
    BuiltinConflict {
        /// Plugin name.
        plugin: String,
        /// Canonical key.
        key: String,
    },
    /// Two plugins use the same key on overlapping views; `plugin` is hidden in favour of `other`.
    DuplicateKey {
        /// Hidden plugin.
        plugin: String,
        /// Winning plugin.
        other: String,
        /// Canonical key.
        key: String,
    },
}

/// A plugin that loaded successfully and is ready to bind.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginEntry {
    /// Plugin name (its key in `plugins.yaml`).
    pub name: String,
    /// Canonical shortcut.
    pub shortcut: Shortcut,
    /// The plugin definition as written.
    pub plugin: Plugin,
    /// Inputs to prompt for before running.
    pub inputs: Vec<InputSpec>,
    /// Parsed, unexpanded pipe stages.
    pub pipes: Vec<CommandSpec>,
}

/// All loaded plugins, plus the built-in keys they must not silently clash with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginSet {
    entries: Vec<PluginEntry>,
    builtin_keys: BTreeSet<String>,
}

/// Winner ordering shared by conflict resolution and warnings:
/// `override: true` beats not, then the name decides.
fn precedence<'a>(a: &'a PluginEntry, b: &'a PluginEntry) -> std::cmp::Ordering {
    (!a.plugin.override_)
        .cmp(&!b.plugin.override_)
        .then_with(|| a.name.cmp(&b.name))
}

impl std::fmt::Display for PluginWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidShortcut { plugin, reason } => {
                write!(
                    f,
                    "plugin {plugin:?} was not loaded: its shortCut can't be bound ({reason})"
                )
            }
            Self::NonCanonicalShortcut {
                plugin,
                given,
                canonical,
            } => write!(
                f,
                "plugin {plugin:?}: shortCut {given:?} works, but k9s spells it {canonical:?}"
            ),
            Self::EmptyCommand { plugin } => {
                write!(f, "plugin {plugin:?} was not loaded: it has no command")
            }
            Self::InvalidPlugin { plugin, reason } => {
                write!(f, "plugin {plugin:?} was not loaded: {reason}")
            }
            Self::InvalidPipe { plugin, reason } => {
                write!(f, "plugin {plugin:?}: a pipes entry was skipped ({reason})")
            }
            Self::NoScopes { plugin } => {
                write!(f, "plugin {plugin:?} has no scopes, so no view offers it")
            }
            Self::BuiltinConflict { plugin, key } => write!(
                f,
                "plugin {plugin:?} was skipped: {key} is a built-in k9rs key. \
                 Add `override: true` to the plugin to use it instead, \
                 or give it another shortCut"
            ),
            Self::DuplicateKey { plugin, other, key } => write!(
                f,
                "plugin {plugin:?} is hidden where plugin {other:?} also uses {key}; \
                 give one of them another shortCut"
            ),
        }
    }
}

impl PluginSet {
    /// Load `plugins`, checking them against `builtin_keys` (k9s key names).
    ///
    /// Returns the set and every warning found. Plugins that cannot be bound
    /// are left out of the set; conflicts are resolved per view in
    /// [`PluginSet::plugins_for`].
    pub fn from_config(plugins: &Plugins, builtin_keys: &[&str]) -> (Self, Vec<PluginWarning>) {
        let builtin_keys: BTreeSet<String> = builtin_keys
            .iter()
            .map(|k| parse_shortcut(k).map_or_else(|_| (*k).to_owned(), |s| s.as_str().to_owned()))
            .collect();
        let mut warnings = Vec::new();
        let mut entries: Vec<PluginEntry> = Vec::new();

        for (name, plugin) in &plugins.plugins {
            let shortcut = match parse_shortcut(&plugin.short_cut) {
                Ok(s) => s,
                Err(e) => {
                    warnings.push(PluginWarning::InvalidShortcut {
                        plugin: name.clone(),
                        reason: e.to_string(),
                    });
                    continue;
                }
            };
            if !shortcut.k9s_accepts() {
                warnings.push(PluginWarning::NonCanonicalShortcut {
                    plugin: name.clone(),
                    given: plugin.short_cut.clone(),
                    canonical: shortcut.as_str().to_owned(),
                });
            }
            if plugin.command.trim().is_empty() {
                warnings.push(PluginWarning::EmptyCommand {
                    plugin: name.clone(),
                });
                continue;
            }
            if let Err(reason) = check_definitions(&plugin.inputs) {
                warnings.push(PluginWarning::InvalidPlugin {
                    plugin: name.clone(),
                    reason,
                });
                continue;
            }
            let mut pipes = Vec::new();
            for pipe in &plugin.pipes {
                match parse_pipe(pipe) {
                    Ok(stage) => pipes.push(stage),
                    Err(e) => warnings.push(PluginWarning::InvalidPipe {
                        plugin: name.clone(),
                        reason: e.to_string(),
                    }),
                }
            }
            if plugin.scopes.is_empty() {
                warnings.push(PluginWarning::NoScopes {
                    plugin: name.clone(),
                });
            }
            if builtin_keys.contains(shortcut.as_str()) && !plugin.override_ {
                warnings.push(PluginWarning::BuiltinConflict {
                    plugin: name.clone(),
                    key: shortcut.as_str().to_owned(),
                });
            }
            entries.push(PluginEntry {
                name: name.clone(),
                shortcut,
                plugin: plugin.clone(),
                inputs: required_inputs(plugin),
                pipes,
            });
        }

        for i in 0..entries.len() {
            for j in i + 1..entries.len() {
                let (a, b) = (&entries[i], &entries[j]);
                if a.shortcut != b.shortcut || !scopes_overlap(&a.plugin.scopes, &b.plugin.scopes) {
                    continue;
                }
                let (winner, loser) = if precedence(a, b).is_le() {
                    (a, b)
                } else {
                    (b, a)
                };
                warnings.push(PluginWarning::DuplicateKey {
                    plugin: loser.name.clone(),
                    other: winner.name.clone(),
                    key: loser.shortcut.as_str().to_owned(),
                });
            }
        }

        (
            Self {
                entries,
                builtin_keys,
            },
            warnings,
        )
    }

    /// Every loaded plugin, in name order.
    pub fn entries(&self) -> &[PluginEntry] {
        &self.entries
    }

    /// Look up a plugin by name.
    pub fn get(&self, name: &str) -> Option<&PluginEntry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// The plugins that bind in the view described by `ctx`, in name order.
    ///
    /// Filters by scope; in read-only mode hides `dangerous` plugins; then keeps
    /// one plugin per key, preferring `override: true`. A key that clashes with a
    /// built-in is dropped unless some plugin overrides it.
    pub fn plugins_for(&self, ctx: &ScopeCtx<'_>, read_only: bool) -> Vec<&PluginEntry> {
        let aliases = ctx.aliases();
        let mut candidates: Vec<&PluginEntry> = self
            .entries
            .iter()
            .filter(|e| scope_matches(&e.plugin.scopes, &aliases))
            .filter(|e| !(read_only && e.plugin.dangerous))
            .collect();
        candidates.sort_by(|a, b| precedence(a, b));

        let mut taken: BTreeSet<&str> = BTreeSet::new();
        let mut out = Vec::new();
        for e in candidates {
            let key = e.shortcut.as_str();
            if taken.contains(key) {
                continue;
            }
            if self.builtin_keys.contains(key) && !e.plugin.override_ {
                continue;
            }
            taken.insert(key);
            out.push(e);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Build the process for plugin `name` against `vars`.
    pub fn command(&self, name: &str, vars: &Vars) -> Option<CommandSpec> {
        self.get(name).map(|e| build_command(e, vars))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::ScopeCtx;
    use k9rs_config::k9s::Scalar;

    fn plugins(yaml: &str) -> Plugins {
        k9rs_config::parse_str::<Plugins>("test", yaml)
            .unwrap()
            .value
    }

    fn ctx<'a>(plural: &'a str, shorts: &'a [String], container: bool) -> ScopeCtx<'a> {
        ScopeCtx {
            resource_plural: plural,
            resource_singular: "",
            short_names: shorts,
            gvr_string: "",
            is_container_view: container,
        }
    }

    const BASE: &str = "
plugins:
  logs:
    shortCut: Ctrl-L
    scopes: [pods]
    command: stern
    args: [$NAME]
  ro-danger:
    shortCut: Shift-X
    scopes: [all]
    command: rm
    dangerous: true
    args: [x]
  containers-only:
    shortCut: Shift-X
    scopes: [containers]
    command: echo
    args: [hi]
  nothing:
    shortCut: Shift-N
    command: echo
";

    #[test]
    fn scope_and_read_only_gating() {
        let (set, _) = PluginSet::from_config(&plugins(BASE), &[]);
        let shorts: Vec<String> = vec![];
        let pods = set.plugins_for(&ctx("pods", &shorts, false), false);
        let names: Vec<&str> = pods.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["logs", "ro-danger"]);
        let ro = set.plugins_for(&ctx("pods", &shorts, false), true);
        assert_eq!(
            ro.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["logs"]
        );
        let cont = set.plugins_for(&ctx("containers", &shorts, true), false);
        // Both `Shift-X` plugins apply here; the name-order winner keeps the key.
        assert_eq!(
            cont.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["containers-only"]
        );
    }

    #[test]
    fn same_key_on_overlapping_views_is_resolved_per_view() {
        let (set, warnings) = PluginSet::from_config(&plugins(BASE), &[]);
        // `ro-danger` (all) and `containers-only` share Shift-X and neither overrides.
        assert!(warnings.contains(&PluginWarning::DuplicateKey {
            plugin: "ro-danger".into(),
            other: "containers-only".into(),
            key: "Shift-X".into(),
        }));
        let shorts: Vec<String> = vec![];
        let cont = set.plugins_for(&ctx("containers", &shorts, true), false);
        let shift_x: Vec<_> = cont
            .iter()
            .filter(|e| e.shortcut.as_str() == "Shift-X")
            .collect();
        assert_eq!(shift_x.len(), 1);
    }

    #[test]
    fn override_beats_builtin_and_plain_plugin_is_dropped() {
        let y = "
plugins:
  plain:
    shortCut: Ctrl-L
    scopes: [all]
    command: a
  forced:
    shortCut: Ctrl-K
    override: true
    scopes: [all]
    command: b
  blocked:
    shortCut: Ctrl-K
    scopes: [all]
    command: c
";
        let (set, warnings) = PluginSet::from_config(&plugins(y), &["Ctrl-L", "Ctrl-K"]);
        assert!(warnings.contains(&PluginWarning::BuiltinConflict {
            plugin: "plain".into(),
            key: "Ctrl-L".into()
        }));
        let shorts: Vec<String> = vec![];
        let v = set.plugins_for(&ctx("pods", &shorts, false), false);
        let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["forced"],
            "override wins; plain loses to the builtin"
        );
    }

    #[test]
    fn invalid_plugins_are_reported_and_left_out() {
        let y = "
plugins:
  nokey:
    scopes: [all]
    command: a
  badkey:
    shortCut: Alt-x
    scopes: [all]
    command: a
  nocmd:
    shortCut: Shift-Q
    scopes: [all]
  baddef:
    shortCut: Shift-B
    scopes: [all]
    command: a
    inputs:
      - name: n
        type: bool
        default: maybe
  lenient:
    shortCut: ctrl-s
    scopes: [all]
    command: a
    pipes:
      - less
      - jq 'open
      - jq -r .
";
        let (set, warnings) = PluginSet::from_config(&plugins(y), &[]);
        let names: Vec<&str> = set.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["lenient"]);
        assert_eq!(set.get("lenient").unwrap().pipes.len(), 1);
        assert!(warnings.iter().any(
            |w| matches!(w, PluginWarning::InvalidShortcut { plugin, .. } if plugin == "nokey")
        ));
        assert!(warnings.iter().any(
            |w| matches!(w, PluginWarning::InvalidShortcut { plugin, .. } if plugin == "badkey")
        ));
        assert!(
            warnings
                .iter()
                .any(|w| matches!(w, PluginWarning::EmptyCommand { plugin } if plugin == "nocmd"))
        );
        assert!(warnings.iter().any(
            |w| matches!(w, PluginWarning::InvalidPlugin { plugin, .. } if plugin == "baddef")
        ));
        assert!(warnings.iter().any(|w| matches!(w, PluginWarning::NonCanonicalShortcut { canonical, .. } if canonical == "Ctrl-S")));
        assert_eq!(
            warnings
                .iter()
                .filter(|w| matches!(w, PluginWarning::InvalidPipe { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn builds_argv_with_expanded_args_and_flags() {
        let y = "
plugins:
  debug:
    shortCut: Shift-D
    scopes: [containers]
    command: kubectl
    dangerous: true
    background: true
    args: [debug, -n, $NAMESPACE, $POD, --image=$INPUT_IMAGE, --target=$NAME]
    inputs:
      - name: image
        type: string
        required: true
    pipes:
      - 'jq -r .items[].name'
";
        let (set, w) = PluginSet::from_config(&plugins(y), &[]);
        assert!(w.is_empty(), "{w:?}");
        let mut vars = Vars::from_selection(&crate::vars::Selection {
            namespace: "web".into(),
            name: "app".into(),
            pod: Some("api-7f".into()),
            ..Default::default()
        });
        vars.insert_inputs(&std::collections::BTreeMap::from([(
            "image".to_owned(),
            "busybox; id".to_owned(),
        )]));
        let cmd = set.command("debug", &vars).unwrap();
        assert_eq!(cmd.program, "kubectl");
        assert_eq!(
            cmd.args,
            vec![
                "debug",
                "-n",
                "web",
                "api-7f",
                "--image=busybox; id",
                "--target=app"
            ]
        );
        assert!(cmd.background && cmd.dangerous && cmd.needs_confirm);
        assert!(cmd.env.is_empty());
        assert_eq!(cmd.pipes.len(), 1);
        assert_eq!(cmd.pipes[0].program, "jq");
        assert_eq!(cmd.pipes[0].args, vec!["-r", ".items[].name"]);
    }

    #[test]
    fn confirm_defaults_follow_inputs() {
        let p = Plugin {
            inputs: vec![k9rs_config::k9s::PluginInput {
                name: "a".into(),
                default: Some(Scalar("x".into())),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(p.should_confirm());
    }
}
