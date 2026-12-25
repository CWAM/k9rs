//! PTY tests for backlog fixes: set image, `ReplicaSet` rollback, hotkeys,
//! jumps, per-context read-only, namespaces, logs and plugin overrides.
#![cfg(unix)]

use k9rs_e2e::pty::{Session, WAIT};
use k9rs_fakeapi::Options;

/// Wait until `pred` holds on the fake cluster.
fn eventually(s: &Session, what: &str, pred: impl Fn(&Session) -> bool) {
    let end = std::time::Instant::now() + WAIT;
    while !pred(s) {
        assert!(
            std::time::Instant::now() < end,
            "timed out waiting for {what}\n{}",
            s.term.screen()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn images(s: &Session, plural: &str) -> Vec<String> {
    let (_, items) = s.api.store().list("apps", plural, Some("default"));
    items
        .iter()
        .filter_map(|d| {
            d.pointer("/spec/template/spec/containers/0/image")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        })
        .collect()
}

#[test]
fn i_sets_the_image_of_a_deployment() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("/web\r");
    s.term.expect("2/2");
    s.term.send("i");
    s.term.expect("Set image of");
    // To the image field, then replace the tag.
    s.term.send("\t\x7f\x7f\x7f\x7f9.9\r");
    eventually(&s, "the new image", |s| {
        images(s, "deployments").iter().any(|i| i == "nginx:9.9")
    });
}

const HISTORY: &str = r#"
apiVersion: apps/v1
kind: Deployment
metadata: {name: roll, namespace: default, annotations: {deployment.kubernetes.io/revision: "2"}}
spec:
  replicas: 1
  selector: {matchLabels: {app: roll}}
  template:
    metadata: {labels: {app: roll}}
    spec: {containers: [{name: c, image: "img:2"}]}
---
apiVersion: apps/v1
kind: ReplicaSet
metadata:
  name: roll-old
  namespace: default
  labels: {app: roll}
  annotations: {deployment.kubernetes.io/revision: "1"}
  ownerReferences: [{apiVersion: apps/v1, kind: Deployment, name: roll, controller: true}]
spec:
  replicas: 0
  selector: {matchLabels: {app: roll}}
  template:
    metadata: {labels: {app: roll}}
    spec: {containers: [{name: c, image: "img:1"}]}
status: {replicas: 0}
"#;

#[test]
fn ctrl_l_rolls_back_to_a_replicaset() {
    let opts = Options {
        extra_fixtures: vec![HISTORY.to_owned()],
        ..Options::default()
    };
    let Some(mut s) = Session::start(opts, &[]) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":rs\r");
    s.term.expect("roll-old");
    s.term.send("/roll-old\r");
    s.term.expect_gone("web-7d9f8b6c5");
    s.term.send("\x0c"); // ctrl-l
    s.term.expect("Roll the owning deployment back");
    s.term.send("y");
    eventually(&s, "the rollback", |s| {
        images(s, "deployments").iter().any(|i| i == "img:1")
    });
}

/// Start k9rs with files under its config directory.
fn with_config(files: &'static [(&'static str, &'static str)], args: &[&str]) -> Option<Session> {
    let s = Session::start_with(Options::default(), args, |home| {
        for (name, text) in files {
            let path = home.join("config/k9rs").join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write config");
        }
        Vec::new()
    })?;
    s.term.expect("crashloop");
    Some(s)
}

#[test]
fn hot_keys_run_commands_and_report_conflicts() {
    let files = &[(
        "hotkeys.yaml",
        "hotKeys:\n  dp:\n    shortCut: Shift-1\n    description: my-deployments\n    command: ':deploy'\n    keepHistory: true\n  age:\n    shortCut: Shift-A\n    override: true\n    command: svc\n  bad:\n    shortCut: Ctrl-D\n    command: pods\n",
    )];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    s.term
        .expect("hotkeys not bound: bad (Ctrl-D): key is taken");
    s.term.send("!"); // shift-1
    s.term.expect("UP-TO-DATE");
    s.term.send("q"); // keepHistory: the pods are still below
    s.term.expect("crashloop");
    // Shift-A sorts by age unless a hot key overrides it.
    s.term.send("A");
    s.term.expect("CLUSTER-IP");
    s.term.send("q"); // no keepHistory: nothing below, so this quits
    assert!(s.term.wait_exit(WAIT).is_some(), "{}", s.term.screen());
}

#[test]
fn enter_follows_a_custom_jump() {
    let files = &[(
        "jumps.yaml",
        "jumps:\n  apps/v1/deployments:\n    targetGVR: v1/services\n    fieldSelector: metadata.name={{.metadata.name}}\n",
    )];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("/web\r");
    s.term.expect("2/2");
    s.term.send("\r");
    s.term.expect("CLUSTER-IP");
    s.term.expect("web");
    s.term.expect_gone("web-7d9f8b6c5");
}

#[test]
fn a_context_can_be_read_only() {
    let files = &[(
        "clusters/k9rs-fake/k9rs-fake/config.yaml",
        "k9s:\n  readOnly: true\n",
    )];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("/web\r");
    s.term.expect("2/2");
    s.term.send("i");
    s.term.expect("read-only mode: Set image is disabled");
    let screen = s.term.screen();
    assert!(!screen.contains("Set image of"), "{screen}");
}

#[test]
fn an_overriding_plugin_takes_a_sort_key() {
    let files = &[(
        "plugins.yaml",
        "plugins:\n  mine:\n    shortCut: Shift-N\n    override: true\n    scopes: [pods]\n    background: true\n    command: echo\n    args: [sort-key-taken]\n",
    )];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    s.term.send("/crashloop\r");
    s.term.expect_gone("done-x7k2p");
    s.term.send("N");
    s.term.expect("sort-key-taken");
}

#[test]
fn helm_and_xray_keep_to_the_selected_namespaces() {
    let Some(mut s) = Session::start(Options::default(), &["-n", "demo,kube-system"]) else {
        return;
    };
    s.term.expect("NS: demo,kube-system");
    s.term.expect("etcd-k9rs");
    s.term.send(":xray deploy\r");
    s.term.expect("coredns");
    let screen = s.term.screen();
    assert!(!screen.contains("web-7d9f8b6"), "{screen}");
}

#[test]
fn a_workload_without_pods_says_so() {
    const LONELY: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: lonely, namespace: default}\nspec:\n  replicas: 0\n  selector: {matchLabels: {app: lonely}}\n  template:\n    metadata: {labels: {app: lonely}}\n    spec: {containers: [{name: c, image: i}]}\n";
    let opts = Options {
        extra_fixtures: vec![LONELY.to_owned()],
        ..Options::default()
    };
    let Some(mut s) = Session::start(opts, &[]) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":deploy\r");
    s.term.expect("lonely");
    s.term.send("/lonely\r");
    s.term.expect_gone("2/2");
    s.term.send("l");
    s.term.expect("no pods match app=lonely");
}

#[test]
fn switching_context_can_follow_into_the_kubeconfig() {
    let files = &[("config.yaml", "k9rs:\n  sync_kubectl_context: true\n")];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    let before = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    s.term.send(":ctx k9rs-fake-system\r");
    s.term.expect("kubectl context is now k9rs-fake-system");
    let after = std::fs::read_to_string(s.kubeconfig()).expect("kubeconfig");
    assert_eq!(
        after,
        before.replace(
            "current-context: k9rs-fake\n",
            "current-context: k9rs-fake-system\n"
        )
    );
}

#[test]
fn import_update_shows_changes_and_asks() {
    let Some(bin) = k9rs_e2e::pty::k9rs_binary() else {
        return;
    };
    let home = tempfile::tempdir().expect("tempdir");
    let source = home.path().join("config/k9s/aliases.yaml");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
    std::fs::write(&source, "aliases:\n  dd: apps/v1/deployments\n").expect("write");
    let run = |args: &[&str]| {
        let out = std::process::Command::new(&bin)
            .args(["config", "import"])
            .args(args)
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_STATE_HOME", home.path().join("state"))
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run k9rs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(&["--yes"]);
    std::fs::write(&source, "aliases:\n  zz: v1/pods\n").expect("write");
    let imported = home.path().join("config/k9rs/aliases.yaml");
    let asked = run(&["--update"]);
    assert!(asked.contains("Changed: aliases"), "{asked}");
    assert!(asked.contains("apply? [y/N]"), "{asked}");
    assert!(
        std::fs::read_to_string(&imported)
            .expect("read")
            .contains("dd")
    );
    run(&["--update", "--yes"]);
    assert!(
        std::fs::read_to_string(&imported)
            .expect("read")
            .contains("zz")
    );
}

/// The fake server has no priority classes of its own, so a CRD serves them
/// under the real group; k9rs picks its built-in descriptor by GVR.
const PRIORITY_CLASSES: &str = r"
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: priorityclasses.scheduling.k8s.io}
spec:
  group: scheduling.k8s.io
  scope: Cluster
  names: {plural: priorityclasses, singular: priorityclass, kind: PriorityClass, listKind: PriorityClassList, shortNames: [pc]}
  versions:
    - name: v1
      served: true
      storage: true
      schema: {openAPIV3Schema: {type: object, x-kubernetes-preserve-unknown-fields: true}}
---
apiVersion: scheduling.k8s.io/v1
kind: PriorityClass
metadata: {name: urgent}
value: 1000000
globalDefault: true
";

#[test]
fn priority_classes_open_with_their_descriptor_columns() {
    let opts = Options {
        extra_fixtures: vec![PRIORITY_CLASSES.to_owned()],
        ..Options::default()
    };
    let Some(mut s) = Session::start(opts, &[]) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":priorityclasses\r");
    s.term.expect("GLOBAL-DEFAULT");
    s.term.expect("urgent");
    s.term.expect("1000000");
}

/// `:readonly off` must be refused and leave the badge.
fn stays_read_only(s: &mut Session, why: &str) {
    s.term.expect("[read-only]");
    s.term.send(":readonly off\r");
    s.term.expect(why);
    let screen = s.term.screen();
    assert!(screen.contains("[read-only]"), "{screen}");
    assert!(!screen.contains("Turn read-only mode off?"), "{screen}");
}

#[test]
fn the_toggle_cannot_lift_the_readonly_flag_or_setting() {
    // `--readonly` beats a context that allows writes, override or not.
    let Some(mut s) = Session::start_with(Options::default(), &["--readonly"], |home| {
        let dir = home.join("config/k9rs/clusters/k9rs-fake/k9rs-fake");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("config.yaml"), "k9s:\n  readOnly: false\n").expect("write");
        vec![("K9RS_ALLOW_READONLY_OVERRIDE".into(), "1".into())]
    }) else {
        return;
    };
    stays_read_only(&mut s, "started with --readonly");

    let files = &[("config.yaml", "k9s:\n  readOnly: true\n")];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    stays_read_only(&mut s, "the configuration sets readOnly: true");
}

#[test]
fn syncing_the_context_does_not_reload_the_session() {
    let files = &[("config.yaml", "k9rs:\n  sync_kubectl_context: true\n")];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    s.term.send(":ctx k9rs-fake-system\r");
    s.term.expect("kubectl context is now k9rs-fake-system");
    s.term.send(":deploy default\r");
    s.term.expect("UP-TO-DATE");
    // Well past the watcher's debounce.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let output = s.term.output();
    for reaction in [
        "credentials reloaded",
        "contexts updated",
        "reconnected",
        "cannot be read",
    ] {
        assert!(
            !output.contains(reaction),
            "{reaction}\n{}",
            s.term.screen()
        );
    }
    assert!(s.term.screen().contains("UP-TO-DATE"));
    // The watch is still on: an edit by someone else is picked up.
    let rotated = std::fs::read_to_string(s.kubeconfig())
        .expect("kubeconfig")
        .replace("fake-token", "rotated");
    std::fs::write(s.kubeconfig(), rotated).expect("write");
    s.term.expect("credentials reloaded");
}

/// A kind without a descriptor: its rows carry metadata only, so the field
/// selector goes to the API server.
#[test]
fn a_custom_jump_sends_its_field_selector() {
    let files = &[(
        "jumps.yaml",
        "jumps:\n  apps/v1/deployments:\n    targetGVR: demo.k9rs.dev/v1/widgets\n    targetNamespace: all\n    fieldSelector: spec.size=3\n",
    )];
    let Some(mut s) = with_config(files, &[]) else {
        return;
    };
    s.term.send(":deploy\r");
    s.term.expect("UP-TO-DATE");
    s.term.send("/web\r");
    s.term.expect("2/2");
    s.term.send("\r");
    s.term.expect("spec.size=3");
    s.term.expect("sprocket");
    s.term.expect_gone("UP-TO-DATE");
    assert!(!s.term.screen().contains(" cog "), "{}", s.term.screen());
}
