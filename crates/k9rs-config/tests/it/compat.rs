#![expect(
    clippy::result_large_err,
    reason = "test code: config errors carry source text for miette snippets"
)]
//! Compatibility tests against k9s's own files (ADR-0005). Fixtures in
//! `tests/fixtures/` are copied from k9s (Apache-2.0, see the README there).

use std::path::{Path, PathBuf};

use k9rs_config::k9s::{Aliases, ContextConfigFile, HotKeys, K9sFile, Plugins, SkinFile, Views};
use k9rs_config::{load_file, parse_str};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn load_skin(p: &Path) -> Result<k9rs_config::Loaded<SkinFile>, k9rs_config::ConfigError> {
    k9rs_config::k9s::parse_skin(
        &p.display().to_string(),
        &std::fs::read_to_string(p).unwrap(),
    )
}

fn yaml_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    v.retain(|p| p.extension().is_some_and(|e| e == "yaml"));
    v.sort();
    v
}

#[test]
fn config_fixtures() {
    let l = load_file::<K9sFile>(&fx("config-k9s.yaml")).unwrap();
    let k = &l.value.k9s;
    assert!(k.live_view_auto_refresh);
    assert!((k.refresh_rate - 2.0).abs() < f32::EPSILON);
    assert_eq!(k.api_server_timeout, "10s");
    assert_eq!(k.logger.tail, 200);
    assert_eq!(k.logger.buffer, 2000);
    assert_eq!(k.shell_pod.as_ref().unwrap().image, "busybox:1.37.0");
    assert_eq!(k.thresholds.cpu.critical, 90);
    assert!(l.warnings.is_empty(), "{:?}", l.warnings);

    // expected.yaml uses the string form of gpuVendors.
    let l = load_file::<K9sFile>(&fx("config-expected.yaml")).unwrap();
    assert!(!l.value.k9s.gpu_vendors.is_empty());

    // k9s's deliberately broken file (misspelt keys, `yes` booleans) loads
    // with warnings.
    let l = load_file::<K9sFile>(&fx("config-toast.yaml"))
        .unwrap_or_else(|e| panic!("should load with warnings, got {}", e.summary()));
    let w: Vec<_> = l.warnings.iter().map(ToString::to_string).collect();
    assert!(w.iter().any(|m| m.contains("disablePodCounts")), "{w:?}");
    assert!(w.iter().any(|m| m.contains("shellPods")), "{w:?}");
}

#[test]
fn aliases_hotkeys_views_plugins() {
    let a = load_file::<Aliases>(&fx("aliases.yaml")).unwrap().value;
    assert_eq!(a.aliases["dp"], "apps/v1/deployments");
    let h = load_file::<HotKeys>(&fx("hotkeys.yaml")).unwrap().value;
    assert!(!h.hot_keys.is_empty());
    let v = load_file::<Views>(&fx("views.yaml")).unwrap().value;
    assert!(v.views.contains_key("v1/pods"));
    assert!(!v.views.contains_key("v1/pod"));
    assert!(v.views.contains_key("v1/pods@ns*"));
    for cols in v.views.values() {
        for c in &cols.columns {
            let _ = k9rs_config::k9s::files::ColumnSpec::parse(c);
        }
    }
    let p = load_file::<Plugins>(&fx("plugins/plugins.yaml"))
        .unwrap()
        .value;
    let blah = &p.plugins["blah"];
    assert_eq!(blah.short_cut, "shift-s");
    assert_eq!(blah.args.len(), 3);
    assert!(blah.should_confirm());
    // k9s's broken plugin file (`scoped:` for `scopes:`) is warned about.
    let broken = load_file::<Plugins>(&fx("plugins/plugins-toast.yaml")).unwrap();
    assert!(
        broken.warnings.iter().any(|w| w.message.contains("scoped")),
        "{:?}",
        broken.warnings
    );
    // snippet shapes: single plugin and multi map
    let one = load_file::<Plugins>(&fx("plugins/snippet.1.yaml"))
        .unwrap()
        .value;
    assert_eq!(one.plugins.len(), 1);
    assert!(one.plugins[""].overwrite_output);
    let multi = load_file::<Plugins>(&fx("plugins/snippet.multi.yaml"))
        .unwrap()
        .value;
    assert_eq!(multi.plugins.len(), 2);
}

#[test]
fn context_configs() {
    let c = load_file::<ContextConfigFile>(&fx("context-ct-1-1.yaml"))
        .unwrap()
        .value;
    assert_eq!(c.k9s.cluster, "cl-1");
    assert_eq!(c.k9s.namespace.active, "ns-1");
    assert_eq!(c.k9s.namespace.favorites, ["default", "ns-1", "ns-2"]);
    load_file::<ContextConfigFile>(&fx("context-aws.yaml")).unwrap();
}

#[test]
fn fixture_skins_parse_or_fail_with_a_position() {
    for (f, clean) in [
        ("skins/stock.yaml", true),
        ("skins/dracula.yaml", true),
        // Has typos k9s ignores (`crumb`, `highlightcolor`).
        ("skins/black-and-wtf.yaml", false),
    ] {
        let l = load_skin(&fx(f)).unwrap_or_else(|e| panic!("{f}: {}", e.summary()));
        assert!(!clean || l.warnings.is_empty(), "{f}: {:?}", l.warnings);
        assert!(!l.value.k9s.body.fg_color.is_empty(), "{f}");
    }
    // `info:` is a list in this skin, which is the wrong shape.
    let e = load_skin(&fx("skins/boarked.yaml")).unwrap_err();
    assert!(e.position().is_some(), "{}", e.summary());
    // An empty skin is valid and means "all defaults".
    load_skin(&fx("skins/empty.yaml")).unwrap();
}

#[test]
fn every_k9s_skin_context_config_and_sample_file_parses() {
    // Plugin files are loaded by `k9rs-plugin`'s tests.
    let files = yaml_files(&fx("k9s/skins"));
    assert_eq!(files.len(), 44);
    let mut warned = 0;
    for f in &files {
        let l = load_skin(f).unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
        // A few shipped skins contain typos that k9s silently ignores
        // (e.g. `views.help`, `frame.crumb`); we report them as
        // warnings but must stay a small minority.
        warned += usize::from(!l.warnings.is_empty());
    }
    assert!(
        warned * 3 <= files.len(),
        "{warned}/{} skins produced warnings",
        files.len()
    );
    let contexts = yaml_files(&fx("k9s/contexts"));
    assert_eq!(contexts.len(), 5);
    for f in contexts {
        load_file::<ContextConfigFile>(&f)
            .unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
    }
    load_file::<Aliases>(&fx("k9s/aliases-plain.yaml")).unwrap();
    load_file::<K9sFile>(&fx("k9s/config-default.yaml")).unwrap();
}

#[test]
fn plugin_inputs_and_pipes_roundtrip() {
    let y = "plugins:\n  p:\n    shortCut: Shift-P\n    override: true\n    description: d\n    scopes: [pods]\n    command: sh\n    args: [-c, 5, true]\n    dangerous: true\n    background: true\n    overwriteOutput: true\n    pipes: [a, b]\n    inputs:\n      - name: n\n        label: L\n        type: dropdown\n        required: true\n        default: x\n        options: [x, y]\n";
    let p = parse_str::<Plugins>("p.yaml", y).unwrap();
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
    let pl = &p.value.plugins["p"];
    assert!(pl.override_ && pl.dangerous && pl.overwrite_output && pl.background);
    assert_eq!(pl.pipes, ["a", "b"]);
    assert_eq!(pl.args[1].as_str(), "5");
    assert_eq!(pl.args[2].as_str(), "true");
    assert_eq!(pl.inputs[0].options, ["x", "y"]);
    assert_eq!(pl.inputs[0].default.as_ref().unwrap().as_str(), "x");
}
