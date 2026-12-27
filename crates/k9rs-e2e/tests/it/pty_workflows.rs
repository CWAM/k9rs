//! File copy, create, apply and edit through the real binary.
#![cfg(unix)]

use crate::util::{editor, wait_until};

use k9rs_e2e::pty::Session;
use k9rs_fakeapi::Key;
use k9rs_fakeapi::Options;
use serde_json::json;

const POD: &str = "web-7d9f8b6c5-abcde";
const FS: &str = "default/web-7d9f8b6c5-abcde/nginx";

#[test]
fn files_are_copied_down_by_dialog_and_up_by_command() {
    let Some(mut s) = Session::start_ready() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    s.api
        .put_file(FS, "/tmp/hello.txt", &b"hello from the pod"[..]);
    s.term.send("/abcde\r");
    s.term.expect_gone("crashloop");
    s.term.send("t");
    s.term.expect("Remote path");
    s.term.send("\r\r/tmp/hello.txt\r");
    // Replace the default "." by the destination.
    let down = tmp.path().join("down.txt");
    s.term.send(&format!("\x7f{}\r", down.display()));
    s.term.expect("copied 1 file(s)");
    assert_eq!(std::fs::read(&down).expect("copy"), b"hello from the pod");

    std::fs::write(&down, "and back again").expect("write");
    s.term
        .send(&format!(":cp {} {POD}:nginx:/tmp/up.txt\r", down.display()));
    wait_until("upload", || {
        s.api.file(FS, "/tmp/up.txt").as_deref() == Some(&b"and back again"[..])
    });
    s.term.expect("copied 1 file(s)");
}

/// Secrets and config maps are watched by their metadata only: opening one must
/// fetch the whole object, or saving it would drop the data.
#[test]
fn create_apply_edit_and_open_configmaps_and_secrets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let seen = tmp.path().join("seen");
    let copy = seen.display().to_string();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        // Keeps what it was given, renames the template, and sets a title.
        let script = editor(
            home,
            &format!(
                "cp \"$1\" '{copy}'\nsed 's/my-config/made-by-k9rs/' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"\n\
                 printf '\\033]0;editor-title\\007'\n"
            ),
        );
        vec![("EDITOR".into(), script.display().to_string())]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":configmaps\r");
    s.term.expect("DATA");
    s.term.send("\x0e");
    s.term.expect("Applied configmaps default/made-by-k9rs");
    // And as a row of the table (namespace, then name).
    wait_until("the new row", || {
        s.term
            .screen()
            .lines()
            .any(|l| l.trim_start_matches('│').starts_with("made-by-k9rs "))
    });

    let file = tmp.path().join("m.yaml");
    std::fs::write(
        &file,
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: applied-one\n---\n\
         apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: applied-two\n",
    )
    .expect("manifest");
    s.term.send(&format!(":apply {}\r", file.display()));
    s.term.expect("applied-two");
    s.term.expect("applied-one");

    std::fs::remove_file(&seen).expect("the template was edited");
    s.term.send(":cm default /app-config\r");
    // The table before this one has the row too: wait for the filtered one.
    s.term.expect("configmaps(default)[1] /app-config");
    s.term.send("e");
    wait_until("the editor to get the data", || {
        std::fs::read_to_string(&seen).is_ok_and(|t| t.contains("\ndata:"))
    });
    s.term.expect("no changes");
    // The terminal title is set again after the editor.
    wait_until("the title to be set again", || {
        let out = s.term.output();
        out.rfind("editor-title")
            .is_some_and(|at| out[at..].contains("\x1b]0;k9rs: k9rs-fake/default\x07"))
    });

    // Secrets: listed by metadata, TYPE from the Table, fetched when decoded.
    s.term.send(":secrets default\r");
    s.term.expect("helm.sh/release.v1");
    let store = s.api.store();
    let secrets = store.find("", "v1", "secrets").expect("secrets");
    store
        .create(
            &secrets,
            Some("default"),
            serde_json::json!({"apiVersion": "v1", "kind": "Secret",
                "metadata": {"name": "aaa-new", "namespace": "default"},
                "type": "example.org/token", "data": {"token": "aHVudGVyMg=="}}),
        )
        .expect("create");
    let screen = s.term.expect("example.org/token");
    assert!(screen.contains("aaa-new"), "{screen}");
    assert!(!screen.contains("hunter2"), "{screen}");
    // The cursor stayed on the first row's object; the new one is above it.
    s.term.send("k");
    s.term.send("x");
    s.term.expect("token: hunter2");
}

/// `widgets` have no descriptor (their columns come from the server), and keep
/// the generic actions. An edit that fails is kept and offered again.
#[test]
fn a_custom_resource_table_edits_creates_and_deletes_and_keeps_drafts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fail_flag = tmp.path().join("fail");
    std::fs::write(&fail_flag, "").expect("flag");
    let flag = fail_flag.display().to_string();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        let script = editor(
            home,
            &format!(
                "sed 's/size: 3/size: 4/' \"$1\" > \"$1.new\" && cat \"$1.new\" > \"$1\"\n\
                 rm -f \"$1.new\"\ntest ! -e '{flag}'\n"
            ),
        );
        vec![("KUBE_EDITOR".into(), script.display().to_string())]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":widgets\r");
    s.term.expect("sprocket");
    s.term.send("e");
    s.term.expect("your text is kept in");
    std::fs::remove_file(&fail_flag).expect("remove flag");

    s.term.send("e");
    s.term.expect("Reopen the draft");
    s.term.send("\r");
    // Nothing was typed this time: the draft is not applied without asking.
    s.term.expect("Apply the draft as it is?");
    s.term.send("y");
    s.term.expect("Edited");
    // The server has it (the object was fetched: a CRD row holds only cells).
    let (_, widgets) = s
        .api
        .store()
        .list("demo.k9rs.dev", "widgets", Some("default"));
    assert_eq!(widgets[0]["spec"]["size"], 4, "{widgets:?}");

    std::fs::write(&fail_flag, "").expect("flag");
    s.term.send("\x0e");
    s.term.expect("nothing created");
    s.term.send("\x04");
    s.term.expect("Delete widget");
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

/// Set image, `ReplicaSet` rollback, and a kind (served by a CRD under the real
/// group) that opens with its built-in descriptor's columns.
#[test]
fn set_image_and_rollback_change_the_deployment() {
    let opts = Options {
        extra_fixtures: vec![HISTORY.to_owned(), PRIORITY_CLASSES.to_owned()],
        ..Options::default()
    };
    let Some(mut s) = Session::start(opts, &[]) else {
        return;
    };
    s.term.expect("crashloop");
    s.term.send(":deploy /web\r");
    s.term.expect("deployments(default)[1] /web");
    s.term.send("i");
    s.term.expect("Set image of");
    // To the image field, then replace the tag.
    s.term.send("\t\x7f\x7f\x7f\x7f9.9\r");
    wait_until("the new image", || {
        images(&s, "deployments").iter().any(|i| i == "nginx:9.9")
    });

    s.term.send(":rs /roll-old\r");
    s.term.expect("replicasets(default)[1] /roll-old");
    s.term.send("\x0c"); // ctrl-l
    s.term.expect("Roll the owning deployment back");
    s.term.send("y");
    wait_until("the rollback", || {
        images(&s, "deployments").iter().any(|i| i == "img:1")
    });

    s.term.send(":priorityclasses\r");
    s.term.expect("GLOBAL-DEFAULT");
    s.term.expect("urgent");
    s.term.expect("1000000");
}

/// The annotation that repeats a Secret's values is not put in the editor, and
/// saving the edit leaves it on the Secret, even with every annotation block
/// deleted from the buffer.
#[test]
fn editing_a_secret_keeps_the_hidden_last_applied_annotation() {
    const APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";
    let mut saved = std::path::PathBuf::new();
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        saved = home.join("buffer.yaml");
        // Keep the buffer; change the value and drop the annotations shown.
        let script = editor(
            home,
            &format!(
                "cp \"$1\" {}\n\
                 sed -e '/^  annotations:/,/owner:/d' -e 's/czNjcjN0/bmV3/' \"$1\" > \"$1.new\" \
                 && cat \"$1.new\" > \"$1\" && rm -f \"$1.new\"\n",
                saved.display()
            ),
        );
        vec![("EDITOR".into(), script.display().to_string())]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    let store = s.api.store();
    let secrets = store.find("", "v1", "secrets").expect("secrets");
    store
        .create(
            &secrets,
            Some("default"),
            json!({"metadata": {"name": "applied",
                       "annotations": {APPLIED: "{\"stringData\":{\"p\":\"s3cr3t\"}}",
                                       "owner": "me"}},
                   "data": {"p": "czNjcjN0"}}),
        )
        .expect("create");
    s.term.send(":secrets default\r");
    s.term.expect("applied");
    s.term.send("/applied\r");
    s.term.send("e");
    s.term.expect("Edited secrets default/applied");
    let buffer = std::fs::read_to_string(&saved).expect("buffer");
    assert!(buffer.contains("annotation is left out"), "{buffer}");
    assert!(
        !buffer.contains("s3cr3t") && !buffer.contains(APPLIED),
        "{buffer}"
    );
    let now = store
        .get(&Key {
            group: String::new(),
            plural: "secrets".into(),
            ns: "default".into(),
            name: "applied".into(),
        })
        .expect("the secret");
    assert_eq!(now["data"]["p"], "bmV3");
    let annotations = now["metadata"]["annotations"].as_object().expect("kept");
    assert!(annotations.contains_key(APPLIED), "{annotations:?}");
    assert!(!annotations.contains_key("owner"), "{annotations:?}");
}

/// Each edit sends its own change: the second leaves the first in place.
#[test]
fn a_second_edit_keeps_what_the_first_one_set() {
    let Some(mut s) = Session::start_with(Options::default(), &[], |home| {
        // The first run adds `one`, the second `two`.
        let script = editor(
            home,
            &format!(
                "if [ -e {0} ]; then k=two; else k=one; touch {0}; fi\n\
                 awk -v k=\"$k\" '{{ print }} /^data:/ {{ print \"  \" k \": set\" }}' \"$1\" > \"$1.new\" \
                 && cat \"$1.new\" > \"$1\" && rm -f \"$1.new\"\n",
                home.join("first").display()
            ),
        );
        vec![("EDITOR".into(), script.display().to_string())]
    }) else {
        return;
    };
    s.term.expect("crashloop");
    let store = s.api.store();
    let maps = store.find("", "v1", "configmaps").expect("configmaps");
    store
        .create(
            &maps,
            Some("default"),
            json!({"metadata": {"name": "twice"}, "data": {"zero": "set"}}),
        )
        .expect("create");
    let data = || {
        let key = Key {
            group: String::new(),
            plural: "configmaps".into(),
            ns: "default".into(),
            name: "twice".into(),
        };
        store.get(&key).expect("the config map")["data"].clone()
    };
    s.term.send(":configmaps default\r");
    s.term.expect("twice");
    s.term.send("/twice\r");
    s.term.send("e");
    wait_until("the first edit", || data()["one"] == "set");
    s.term.expect("Edited configmaps default/twice");
    // The view's object carries the new version by now.
    std::thread::sleep(std::time::Duration::from_secs(1));
    s.term.send("e");
    wait_until("the second edit", || data()["two"] == "set");
    assert_eq!(data(), json!({"zero": "set", "one": "set", "two": "set"}));
}
