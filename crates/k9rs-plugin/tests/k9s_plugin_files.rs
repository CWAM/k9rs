//! Every plugin file shipped with k9s must load through the Tier-0 engine.
//! Skipped when the k9s source checkout is absent.

use std::path::{Path, PathBuf};

use k9rs_config::k9s::Plugins;
use k9rs_plugin::{ClusterInfo, PluginSet, PluginWarning, ScopeCtx, Selection, Vars};

const PLUGIN_DIR: &str = "/home/claude/k9s-src/plugins";

fn yaml_files() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(PLUGIN_DIR) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    v.sort();
    v
}

#[test]
fn every_k9s_plugin_file_loads_without_errors() {
    let files = yaml_files();
    if files.is_empty() {
        eprintln!("skipping: {PLUGIN_DIR} not present");
        return;
    }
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
    let path = Path::new(PLUGIN_DIR).join("log-stern.yaml");
    let Ok(src) = std::fs::read_to_string(&path) else {
        eprintln!("skipping: {} absent", path.display());
        return;
    };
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

#[test]
#[ignore = "diagnostic: prints warnings for the shipped k9s plugin files"]
fn print_warnings_for_shipped_files() {
    for path in yaml_files() {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_owned();
        let src = std::fs::read_to_string(&path).expect("read");
        let loaded = k9rs_config::parse_str::<Plugins>(&name, &src).expect("parse");
        let (_, warnings) = PluginSet::from_config(&loaded.value, &[]);
        for w in warnings {
            println!("{name}: {w:?}");
        }
    }
}
