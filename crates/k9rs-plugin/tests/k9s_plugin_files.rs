//! Every plugin file shipped with k9s must load through the Tier-0 engine.
//! The files are the copies in `k9rs-config`'s fixtures (see the README there).

use std::path::{Path, PathBuf};

use k9rs_config::k9s::Plugins;
use k9rs_plugin::{ClusterInfo, PluginSet, PluginWarning, ScopeCtx, Selection, Vars};

fn plugin_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../k9rs-config/tests/fixtures/k9s/plugins")
}

fn yaml_files() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(plugin_dir())
        .expect("plugin fixtures")
        .map(|e| e.expect("plugin fixture").path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    v.sort();
    v
}

#[test]
fn every_k9s_plugin_file_loads_without_errors() {
    let files = yaml_files();
    assert_eq!(files.len(), 54);
    let mut total = 0usize;
    for path in files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_owned();
        let src = std::fs::read_to_string(&path).expect("read plugin file");
        let loaded = k9rs_config::parse_str::<Plugins>(&name, &src)
            .unwrap_or_else(|e| panic!("{name}: parse failed: {e:?}"));
        let (set, warnings) = PluginSet::from_config(&loaded.value, &[]);
        for w in &warnings {
            assert!(
                !matches!(
                    w,
                    PluginWarning::InvalidShortcut { .. }
                        | PluginWarning::EmptyCommand { .. }
                        | PluginWarning::InvalidPlugin { .. }
                ),
                "{name}: {w:?}"
            );
        }
        total += set.entries().len();
    }
    assert!(total > 20, "expected many plugins, loaded {total}");
}

#[test]
fn k9s_example_expansion_matches_expected_argv() {
    let src = std::fs::read_to_string(plugin_dir().join("log-stern.yaml")).expect("fixture");
    let loaded = k9rs_config::parse_str::<Plugins>("log-stern.yaml", &src).unwrap();
    let (set, _) = PluginSet::from_config(&loaded.value, &[]);
    let vars = Vars::from_selection(&Selection {
        namespace: "web".into(),
        name: "api-7f".into(),
        cluster: ClusterInfo {
            context: Some("dev".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    let stern = set.get("stern").expect("stern plugin");
    let cmd = k9rs_plugin::build_command(stern, &vars);
    assert_eq!(cmd.program, "stern");
    assert_eq!(
        cmd.args,
        vec!["--tail", "50", "api-7f", "-n", "web", "--context", "dev"]
    );
    let shorts: Vec<String> = vec![];
    let view = ScopeCtx {
        resource_plural: "pods",
        resource_singular: "pod",
        short_names: &shorts,
        gvr_string: "v1/pods",
        is_container_view: false,
    };
    assert!(
        set.plugins_for(&view, false)
            .iter()
            .any(|e| e.name == "stern")
    );
}

/// SEC-4: the confirmation for shell-unsafe values must not get in the way of
/// the k9s plugins on the values a table usually holds.
#[test]
fn k9s_plugins_run_without_a_shell_warning_on_ordinary_values() {
    let mut vars = Vars::new();
    vars.set("NAME", "coredns-5d78c9869d-x2x7q");
    vars.set("NAMESPACE", "kube-system");
    vars.set("FILTER", "coredns-5d78c9869d-x2x7q");
    vars.set("POD", "coredns-5d78c9869d-x2x7q");
    vars.set("COL-NAME", "coredns");
    vars.set(
        "COL-IMAGE",
        "registry.k8s.io/coredns/coredns:v1.11.1@sha256:ab12",
    );
    vars.set("COL-REVISION", "3");
    vars.set("COL-KIND", "Deployment");
    let mut scripts = 0;
    for path in yaml_files() {
        let src = std::fs::read_to_string(&path).expect("read plugin file");
        let loaded = k9rs_config::parse_str::<Plugins>("fixture", &src).unwrap();
        let (set, _) = PluginSet::from_config(&loaded.value, &[]);
        for e in set.entries() {
            scripts += usize::from(k9rs_plugin::runs_shell_script(e));
            let asked = k9rs_plugin::unsafe_shell_values(e, &vars);
            assert_eq!(asked, [], "{}", e.name);
        }
    }
    assert!(scripts > 10, "{scripts} shell plugins");
}

/// The k9s PowerShell plugins pass no `-Command`: PowerShell runs positional
/// arguments as a script all the same.
#[test]
fn k9s_powershell_plugins_are_scripts() {
    let file = "argo-rollouts-powershell.yaml";
    let src = std::fs::read_to_string(plugin_dir().join(file)).expect("fixture");
    let loaded = k9rs_config::parse_str::<Plugins>(file, &src).unwrap();
    let (set, _) = PluginSet::from_config(&loaded.value, &[]);
    let mut vars = Vars::new();
    vars.set("NAME", "web;id");
    assert_eq!(set.entries().len(), 4);
    for e in set.entries() {
        assert!(k9rs_plugin::runs_shell_script(e), "{}", e.name);
        assert_eq!(
            k9rs_plugin::unsafe_shell_values(e, &vars),
            [("NAME".to_owned(), "web;id".to_owned())],
            "{}",
            e.name
        );
    }
}
