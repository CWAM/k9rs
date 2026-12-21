#![allow(clippy::result_large_err)]
//! Compatibility tests against k9s's own files (ADR-0005). Fixtures in
//! `tests/fixtures/` are copied from k9s (Apache-2.0); the bulk tests read the
//! full set from `/home/claude/k9s-src` when it exists and skip otherwise.

use std::path::{Path, PathBuf};

use k9rs_config::k9s::{
    Aliases, ContextConfigFile, HotKeys, Jumps, K9sFile, Plugins, SkinFile, Views,
};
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

fn k9s_src() -> Option<PathBuf> {
    let p = PathBuf::from("/home/claude/k9s-src");
    p.is_dir().then_some(p)
}

fn yaml_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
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
}

#[test]
fn toast_config_warns_about_unknown_keys_but_loads() {
    // k9s's deliberately broken file: misspelt keys, `yes` booleans.
    match load_file::<K9sFile>(&fx("config-toast.yaml")) {
        Ok(l) => {
            let w: Vec<_> = l.warnings.iter().map(ToString::to_string).collect();
            assert!(w.iter().any(|m| m.contains("disablePodCounts")), "{w:?}");
            assert!(w.iter().any(|m| m.contains("shellPods")), "{w:?}");
        }
        Err(e) => panic!("should load with warnings, got {}", e.summary()),
    }
}

#[test]
fn aliases_hotkeys_views_plugins() {
    let a = load_file::<Aliases>(&fx("aliases.yaml")).unwrap().value;
    assert_eq!(a.aliases["dp"], "apps/v1/deployments");
    let h = load_file::<HotKeys>(&fx("hotkeys.yaml")).unwrap().value;
    assert!(!h.hot_keys.is_empty());
    let v = load_file::<Views>(&fx("views.yaml")).unwrap().value;
    assert!(v.get_exact("v1/pods").is_some());
    assert!(v.get_exact("v1/pod").is_none());
    assert!(v.get_exact("v1/pods@ns*").is_some());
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
    assert!(
        !c.k9s.cluster.is_empty()
            || !c.k9s.namespace.active.is_empty()
            || c.k9s.namespace.favorites.is_empty()
    );
    load_file::<ContextConfigFile>(&fx("context-aws.yaml")).unwrap();
}

#[test]
fn broken_files_are_errors_with_positions_not_panics() {
    // `info:` is a list in this skin, which is the wrong shape.
    let e = load_skin(&fx("skins/boarked.yaml")).unwrap_err();
    assert!(e.position().is_some(), "{}", e.summary());
    // `empty.yaml` is valid and means "all defaults".
    load_skin(&fx("skins/empty.yaml")).unwrap();
    // bad plugin file from k9s
    let r = load_file::<Plugins>(&fx("plugins/plugins-toast.yaml"));
    if let Err(e) = r {
        assert!(!e.summary().is_empty());
    }
}

#[test]
fn bundled_fixture_skins_parse() {
    for f in [
        "skins/stock.yaml",
        "skins/dracula.yaml",
        "skins/black-and-wtf.yaml",
    ] {
        let strict = f != "skins/black-and-wtf.yaml"; // has k9s-ignored typos (`crumb`, `highlightcolor`)
        let l = load_skin(&fx(f)).unwrap_or_else(|e| panic!("{f}: {}", e.summary()));
        assert!(!strict || l.warnings.is_empty(), "{f}: {:?}", l.warnings);
        assert!(!l.value.k9s.body.fg_color.is_empty(), "{f}");
    }
}

#[test]
fn all_k9s_skins_parse() {
    let Some(src) = k9s_src() else { return };
    let files = yaml_files(&src.join("skins"));
    assert!(files.len() >= 40, "found {}", files.len());
    let (mut warned, mut total) = (0, 0);
    for f in files {
        let l = load_skin(&f).unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
        // A few shipped skins contain typos that k9s silently ignores
        // (e.g. `views.help`, `frame.crumb`); we report them as
        // warnings but must stay a small minority.
        warned += usize::from(!l.warnings.is_empty());
        total += 1;
    }
    assert!(
        warned * 3 <= total,
        "{warned}/{total} skins produced warnings"
    );
}

#[test]
fn all_k9s_plugins_parse() {
    let Some(src) = k9s_src() else { return };
    let files = yaml_files(&src.join("plugins"));
    assert!(!files.is_empty());
    for f in files {
        let l =
            load_file::<Plugins>(&f).unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
        assert!(!l.value.plugins.is_empty(), "{}", f.display());
        for (n, p) in &l.value.plugins {
            assert!(!p.command.is_empty(), "{}: {n}", f.display());
            assert!(
                !p.short_cut.is_empty() || p.override_,
                "{}: {n}",
                f.display()
            );
        }
    }
}

#[test]
fn all_k9s_testdata_for_modelled_formats_parse() {
    let Some(src) = k9s_src() else { return };
    let td = src.join("internal/config/testdata");
    for f in yaml_files(&td.join("aliases")) {
        load_file::<Aliases>(&f).unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
    }
    for f in yaml_files(&td.join("hotkeys")) {
        load_file::<HotKeys>(&f).unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
    }
    for f in yaml_files(&td.join("views")) {
        load_file::<Views>(&f).unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
    }
    for f in yaml_files(&td.join("configs")) {
        // k9s_toast.yaml is intentionally malformed; it must never panic.
        let _ = parse_str::<K9sFile>(
            &f.display().to_string(),
            &std::fs::read_to_string(&f).unwrap(),
        );
    }
    for f in yaml_files(&td.join("skins")) {
        let _ = load_skin(&f); // boarked.yaml is deliberately wrong
    }
    for f in yaml_files(&src.join("internal/config/data/testdata/configs")) {
        load_file::<ContextConfigFile>(&f)
            .unwrap_or_else(|e| panic!("{}: {}", f.display(), e.summary()));
    }
    // jumps schema example, if present.
    let _ = load_file::<Jumps>(&td.join("jumps.yaml"));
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
