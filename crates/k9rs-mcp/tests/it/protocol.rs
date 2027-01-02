//! Protocol-level tests: a raw JSON-RPC client talks to the server over an
//! in-memory pipe; the server talks to the fake API server.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use k9rs_config::{Env, Os};
use k9rs_fakeapi::{FakeApi, Options};
use k9rs_kube::Kubeconfigs;
use k9rs_mcp::{McpServer, ServerOptions};
use rmcp::ServiceExt;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};

const FIXTURES: &str = r#"
apiVersion: v1
kind: Secret
metadata:
  name: applied-secret
  namespace: default
  annotations:
    kubectl.kubernetes.io/last-applied-configuration: '{"apiVersion":"v1","kind":"Secret","metadata":{"name":"applied-secret","namespace":"default"},"stringData":{"token":"PLAINTEXT-TOKEN"}}'
data: {token: UExBSU5URVhULVRPS0VO}
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: applied
  namespace: default
  managedFields: [{manager: kubectl}]
  annotations:
    kubectl.kubernetes.io/last-applied-configuration: '{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"applied","namespace":"default"},"data":{"colour":"red"}}'
data: {colour: blue}
---
apiVersion: v1
kind: Pod
metadata:
  name: hostile
  namespace: default
  annotations:
    k9rs.fake/log-line: "a\x1b]0;x\x07b\u202e\u009bc\u200b"
    note: "n\x1b\u202e"
spec: {containers: [{name: app, image: busybox}]}
"#;

/// Secret values from the fixtures, in every encoding they appear in.
const SECRET_VALUES: [&str; 3] = ["czNjcjN0", "PLAINTEXT-TOKEN", "UExBSU5URVhULVRPS0VO"];

struct Client {
    write: WriteHalf<DuplexStream>,
    read: Lines<BufReader<ReadHalf<DuplexStream>>>,
    next_id: u64,
}

impl Client {
    async fn send(&mut self, msg: Value) {
        let mut line = msg.to_string();
        line.push('\n');
        self.write.write_all(line.as_bytes()).await.unwrap();
    }

    /// Send a request and return the whole response message.
    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        loop {
            let line = tokio::time::timeout(Duration::from_secs(30), self.read.next_line())
                .await
                .expect("response in time")
                .unwrap()
                .expect("server still open");
            let msg: Value = serde_json::from_str(&line).unwrap();
            if msg["id"] == id {
                return msg;
            }
        }
    }

    /// Call a tool; `Ok` is the text of a success, `Err` of a tool error.
    async fn call(&mut self, tool: &str, args: Value) -> Result<String, String> {
        let msg = self
            .request("tools/call", json!({"name": tool, "arguments": args}))
            .await;
        let result = &msg["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no tool result: {msg}"))
            .to_owned();
        if result["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }

    async fn ok(&mut self, tool: &str, args: Value) -> String {
        self.call(tool, args)
            .await
            .unwrap_or_else(|e| panic!("{tool}: {e}"))
    }

    async fn json(&mut self, tool: &str, args: Value) -> Value {
        serde_json::from_str(&self.ok(tool, args).await).unwrap()
    }

    async fn tool_names(&mut self) -> Vec<String> {
        let msg = self.request("tools/list", json!({})).await;
        msg["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

struct Fixture {
    api: FakeApi,
    client: Client,
    audit: Arc<Mutex<Vec<String>>>,
}

async fn start(deny: &[&str], opts: ServerOptions) -> Fixture {
    let (_, api) = FakeApi::start(Options {
        extra_fixtures: vec![FIXTURES.to_owned()],
        deny: deny.iter().map(|s| (*s).to_owned()).collect(),
        ..Options::default()
    })
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kubeconfig");
    api.write_kubeconfig(&path).unwrap();
    let kubeconfigs = Kubeconfigs::load(&[path]).unwrap();

    let audit = Arc::new(Mutex::new(Vec::new()));
    let sink = audit.clone();
    let opts = ServerOptions {
        audit: Arc::new(move |line| sink.lock().unwrap().push(line.to_owned())),
        ..opts
    };
    let server = McpServer::new(kubeconfigs, opts).unwrap();
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let running = server.serve(theirs).await.unwrap();
        let _ = running.waiting().await;
    });
    let (read, write) = tokio::io::split(ours);
    let mut client = Client {
        write,
        read: BufReader::new(read).lines(),
        next_id: 0,
    };
    let init = client
        .request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "test", "version": "0"}}),
        )
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "k9rs-mcp", "{init}");
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["capabilities"]["resources"].is_object());
    client
        .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
    Fixture { api, client, audit }
}

fn writable() -> ServerOptions {
    ServerOptions {
        allow_write: true,
        ..ServerOptions::default()
    }
}

fn assert_no_secret_values(text: &str) {
    for v in SECRET_VALUES {
        assert!(!text.contains(v), "leaked {v}: {text}");
    }
}

/// The values of column `name`.
fn column(table: &Value, name: &str) -> Vec<String> {
    let i = table["columns"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c == name)
        .unwrap_or_else(|| panic!("no column {name}: {table}"));
    table["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r[i].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn read_only_server_offers_no_write_tools() {
    let mut f = start(&[], ServerOptions::default()).await;
    let names = f.client.tool_names().await;
    for t in [
        "list_contexts",
        "list_resources",
        "get_resource",
        "describe",
        "explain",
        "get_events",
        "get_logs",
        "top_pods",
        "top_nodes",
        "xray",
        "diff_last_applied",
        "can_i",
    ] {
        assert!(names.iter().any(|n| n == t), "missing {t}: {names:?}");
    }
    for t in ["scale", "restart", "delete", "cordon"] {
        assert!(!names.iter().any(|n| n == t), "{t} offered");
        let msg = f
            .client
            .request(
                "tools/call",
                json!({"name": t, "arguments": {"confirm": true, "node": "k9rs-worker"}}),
            )
            .await;
        assert_eq!(msg["error"]["code"], -32602, "{msg}");
        assert!(
            msg["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--allow-write")
        );
    }
    assert!(
        f.audit.lock().unwrap().is_empty(),
        "{:?}",
        f.audit.lock().unwrap()
    );
}

#[tokio::test]
async fn contexts_and_listing() {
    let mut f = start(&[], ServerOptions::default()).await;
    let c = &mut f.client;

    // SEC-9: only the context the server talks to, unless asked for all.
    let contexts = c.json("list_contexts", json!({})).await;
    assert_eq!(contexts["count"], 1, "{contexts}");
    assert_eq!(contexts["contexts"][0]["active"], true);
    assert!(!contexts.to_string().contains("fake-token"));
    let mut all = start(
        &[],
        ServerOptions {
            all_contexts: true,
            ..ServerOptions::default()
        },
    )
    .await;
    let contexts = all.client.json("list_contexts", json!({})).await;
    assert_eq!(contexts["count"], 2);
    assert!(!contexts.to_string().contains("fake-token"));

    let pods = c.json("list_resources", json!({"kind": "po"})).await;
    assert!(column(&pods, "NAMESPACE").contains(&"kube-system".to_owned()));
    assert!(column(&pods, "NAME").contains(&"crashloop".to_owned()));
    assert!(column(&pods, "CPU").iter().any(|v| !v.is_empty()), "{pods}");
    assert_eq!(pods["truncated"], false);

    let limited = c
        .json(
            "list_resources",
            json!({"kind": "pods", "namespace": "default", "limit": 2}),
        )
        .await;
    assert_eq!(limited["count"], 2);
    assert_eq!(limited["truncated"], true);

    let selected = c
        .json(
            "list_resources",
            json!({"kind": "deploy", "label_selector": "app=web", "format": "json"}),
        )
        .await;
    assert_eq!(selected["items"][0]["kind"], "Deployment");
    assert_eq!(selected["count"], 1);

    // Kinds without a built-in descriptor use the server's printer columns.
    let widgets = c.json("list_resources", json!({"kind": "widgets"})).await;
    assert!(!column(&widgets, "NAME").is_empty(), "{widgets}");

    let e = c
        .call("list_resources", json!({"kind": "frobnicators"}))
        .await
        .unwrap_err();
    assert!(e.starts_with("NotFound:"), "{e}");
    let e = c
        .call("list_resources", json!({"kind": "pods", "nope": 1}))
        .await
        .unwrap_err();
    assert!(e.starts_with("InvalidArgument:"), "{e}");
}

#[tokio::test]
async fn secrets_are_redacted_everywhere_by_default() {
    let mut f = start(&[], ServerOptions::default()).await;
    let c = &mut f.client;
    for (tool, args) in [
        (
            "get_resource",
            json!({"kind": "secret", "name": "db-credentials"}),
        ),
        (
            "get_resource",
            json!({"kind": "secret", "name": "applied-secret", "format": "json"}),
        ),
        (
            "describe",
            json!({"kind": "secret", "name": "applied-secret"}),
        ),
        ("list_resources", json!({"kind": "secrets"})),
        (
            "list_resources",
            json!({"kind": "secrets", "format": "json"}),
        ),
        ("xray", json!({"kind": "secret", "name": "applied-secret"})),
        (
            "diff_last_applied",
            json!({"kind": "secret", "name": "applied-secret"}),
        ),
    ] {
        let text = c.ok(tool, args).await;
        assert_no_secret_values(&text);
    }
    let shown = c
        .ok(
            "get_resource",
            json!({"kind": "secret", "name": "db-credentials"}),
        )
        .await;
    assert!(
        shown.contains("password") && shown.contains("<redacted>"),
        "{shown}"
    );

    let e = c
        .call(
            "get_resource",
            json!({"kind": "secret", "name": "db-credentials", "reveal_secrets": true}),
        )
        .await
        .unwrap_err();
    assert!(
        e.starts_with("Forbidden:") && e.contains("--allow-secrets"),
        "{e}"
    );
}

#[tokio::test]
async fn secrets_can_be_revealed_with_the_flag_and_the_argument() {
    let mut f = start(
        &[],
        ServerOptions {
            allow_secrets: true,
            ..ServerOptions::default()
        },
    )
    .await;
    let args = json!({"kind": "secret", "name": "db-credentials"});
    let hidden = f.client.ok("get_resource", args).await;
    assert_no_secret_values(&hidden);
    let shown = f
        .client
        .ok(
            "get_resource",
            json!({"kind": "secret", "name": "db-credentials", "reveal_secrets": true}),
        )
        .await;
    assert!(shown.contains("czNjcjN0"), "{shown}");
}

/// A name must not be able to steer the request to another resource.
#[tokio::test]
async fn path_injection_is_refused() {
    let mut f = start(&[], ServerOptions::default()).await;
    for args in [
        json!({"kind": "pods", "name": "../secrets/db-credentials"}),
        json!({"kind": "pods", "name": "x", "namespace": "default/secrets/db-credentials?"}),
        json!({"kind": "pods", "name": ".."}),
    ] {
        let e = f.client.call("get_resource", args).await.unwrap_err();
        assert!(e.starts_with("InvalidArgument:"), "{e}");
    }
}

#[tokio::test]
async fn get_describe_events_logs() {
    let mut f = start(&[], ServerOptions::default()).await;
    let c = &mut f.client;

    let yaml = c
        .ok("get_resource", json!({"kind": "cm", "name": "applied"}))
        .await;
    assert!(
        yaml.contains("kind: ConfigMap") && yaml.contains("colour: blue"),
        "{yaml}"
    );
    assert!(!yaml.contains("managedFields"));

    let e = c
        .call("get_resource", json!({"kind": "pod", "name": "ghost"}))
        .await
        .unwrap_err();
    assert!(e.starts_with("NotFound:"), "{e}");

    let described = c
        .ok("describe", json!({"kind": "pod", "name": "crashloop"}))
        .await;
    assert!(described.contains("BackOff"), "{described}");
    for want in ["Events:", "Containers:", "Restart Count:  17"] {
        assert!(described.contains(want), "{want}: {described}");
    }

    let events = c
        .json("get_events", json!({"involved_object": "po/crashloop"}))
        .await;
    assert!(column(&events, "REASON").contains(&"BackOff".to_owned()));
    let none = c
        .json("get_events", json!({"involved_object": "nothing-here"}))
        .await;
    assert_eq!(none["count"], 0);

    let logs = c
        .ok("get_logs", json!({"pod": "crashloop", "tail_lines": 3}))
        .await;
    assert_eq!(logs.lines().count(), 3, "{logs}");
    let e = c
        .call("get_logs", json!({"pod": "ghost"}))
        .await
        .unwrap_err();
    assert!(e.starts_with("NotFound:"), "{e}");
    let e = c
        .call("get_logs", json!({"pod": "crashloop", "container": "nope"}))
        .await
        .unwrap_err();
    assert!(e.contains("nope"), "{e}");
}

#[tokio::test]
async fn control_and_bidi_characters_come_back_visible() {
    let mut f = start(&[], ServerOptions::default()).await;
    let c = &mut f.client;

    let logs = c
        .ok("get_logs", json!({"pod": "hostile", "tail_lines": 1}))
        .await;
    assert_eq!(logs, "a<U+001B>]0;x<U+0007>b<U+202E><U+009B>c<U+200B>\n");

    for format in ["yaml", "json"] {
        let got = c
            .ok(
                "get_resource",
                json!({"kind": "pod", "name": "hostile", "format": format}),
            )
            .await;
        assert!(got.contains("n<U+001B><U+202E>"), "{got}");
    }
    let listed = c
        .json("list_resources", json!({"kind": "pods", "format": "json"}))
        .await;
    assert!(listed.to_string().contains("n<U+001B><U+202E>"), "{listed}");

    let described = c
        .ok("describe", json!({"kind": "pod", "name": "hostile"}))
        .await;
    assert!(described.contains("<U+202E>"), "{described}");
    assert!(!described.contains(['\x1b', '\u{202e}']), "{described}");
}

#[tokio::test]
async fn top_xray_diff_can_i() {
    let mut f = start(&[], ServerOptions::default()).await;
    let c = &mut f.client;

    let pods = c.json("top_pods", json!({"sort_by": "memory"})).await;
    assert!(!column(&pods, "MEMORY(MiB)").is_empty(), "{pods}");
    let nodes = c.json("top_nodes", json!({"limit": 1})).await;
    assert_eq!(nodes["count"], 1);
    assert!(
        !column(&nodes, "CPU(m)")[0].is_empty(),
        "no CPU value for the first node"
    );

    let tree = c.ok("xray", json!({"kind": "deploy", "name": "web"})).await;
    assert!(tree.starts_with("Deployment web"), "{tree}");
    assert!(
        tree.contains("ReplicaSet web-7d9f8b6c5") && tree.contains("Pod web-7d9f8b6c5-abcde"),
        "{tree}"
    );

    let diff = c
        .ok(
            "diff_last_applied",
            json!({"kind": "cm", "name": "applied"}),
        )
        .await;
    assert!(
        diff.contains("-   colour: red") && diff.contains("+   colour: blue"),
        "{diff}"
    );
    let e = c
        .call(
            "diff_last_applied",
            json!({"kind": "cm", "name": "app-config"}),
        )
        .await
        .unwrap_err();
    assert!(e.starts_with("NotFound:"), "{e}");

    let yes = c
        .json(
            "can_i",
            json!({"verb": "create", "resource": "pods/exec", "namespace": "default"}),
        )
        .await;
    assert_eq!(yes["allowed"], true);
    assert_eq!(yes["subresource"], "exec");
}

#[tokio::test]
async fn rbac_denials_are_reported() {
    let mut f = start(&["delete", "get"], writable()).await;
    let c = &mut f.client;
    let e = c
        .call("get_resource", json!({"kind": "pod", "name": "crashloop"}))
        .await
        .unwrap_err();
    assert!(e.starts_with("Forbidden:"), "{e}");
    let no = c
        .json("can_i", json!({"verb": "delete", "resource": "pods"}))
        .await;
    assert_eq!(no["allowed"], false);
    let e = c
        .call(
            "delete",
            json!({"kind": "pod", "name": "crashloop", "namespace": "default", "confirm": true}),
        )
        .await
        .unwrap_err();
    assert!(e.starts_with("Forbidden:"), "{e}");
}

fn pointer(
    api: &FakeApi,
    group: &str,
    plural: &str,
    ns: Option<&str>,
    name: &str,
    at: &str,
) -> Option<Value> {
    api.store()
        .list(group, plural, ns)
        .1
        .iter()
        .find(|o| o["metadata"]["name"] == name)
        .map(|o| o.pointer(at).cloned().unwrap_or(Value::Null))
}

#[tokio::test]
async fn writes_need_confirmation_then_apply_and_are_audited() {
    let mut f = start(&[], writable()).await;
    let names = f.client.tool_names().await;
    let calls = [
        (
            "scale",
            json!({"kind": "deploy", "name": "web", "namespace": "default", "replicas": 5}),
        ),
        (
            "restart",
            json!({"kind": "deploy", "name": "web", "namespace": "default"}),
        ),
        (
            "delete",
            json!({"kind": "pod", "name": "crashloop", "namespace": "default"}),
        ),
        ("cordon", json!({"node": "k9rs-worker"})),
    ];
    for (tool, args) in &calls {
        assert!(names.iter().any(|n| n == tool), "{tool} missing");
        for confirm in [None, Some(false)] {
            let mut args = args.clone();
            if let Some(v) = confirm {
                args["confirm"] = v.into();
            }
            let e = f.client.call(tool, args).await.unwrap_err();
            assert!(e.contains("confirm=true"), "{tool}: {e}");
        }
    }
    let replicas = |api: &FakeApi| {
        pointer(
            api,
            "apps",
            "deployments",
            Some("default"),
            "web",
            "/spec/replicas",
        )
    };
    assert_ne!(replicas(&f.api), Some(json!(5)));
    assert!(
        pointer(
            &f.api,
            "",
            "pods",
            Some("default"),
            "crashloop",
            "/metadata"
        )
        .is_some()
    );
    assert!(
        f.audit.lock().unwrap().is_empty(),
        "{:?}",
        f.audit.lock().unwrap()
    );

    for (tool, args) in calls {
        let mut args = args;
        args["confirm"] = true.into();
        f.client.ok(tool, args).await;
    }
    assert_eq!(replicas(&f.api), Some(json!(5)));
    assert!(
        pointer(
            &f.api,
            "",
            "pods",
            Some("default"),
            "crashloop",
            "/metadata"
        )
        .is_none()
    );
    assert_eq!(
        pointer(
            &f.api,
            "",
            "nodes",
            None,
            "k9rs-worker",
            "/spec/unschedulable"
        ),
        Some(json!(true))
    );
    let audit = f.audit.lock().unwrap().join("\n");
    assert!(
        audit.contains("requested context=k9rs-fake delete v1/pods ns=default name=crashloop"),
        "{audit}"
    );
    assert_eq!(audit.matches("succeeded").count(), 4, "{audit}");

    let e = f
        .client
        .call(
            "delete",
            json!({"kind": "pod", "name": "db-0", "confirm": true}),
        )
        .await
        .unwrap_err();
    assert!(e.contains("namespace is required"), "{e}");
}

#[tokio::test]
async fn delete_with_a_uid_spares_an_object_that_took_the_name() {
    let mut f = start(&[], writable()).await;
    let uid = pointer(
        &f.api,
        "",
        "pods",
        Some("default"),
        "crashloop",
        "/metadata/uid",
    )
    .unwrap();
    let args = |uid: Value| {
        json!({"kind": "pod", "name": "crashloop", "namespace": "default",
               "uid": uid, "confirm": true})
    };
    let e = f
        .client
        .call("delete", args(json!("stale")))
        .await
        .unwrap_err();
    assert!(e.contains("changed since you selected it"), "{e}");
    f.client.ok("delete", args(uid)).await;
}

#[tokio::test]
async fn responses_are_capped_with_a_marker() {
    let mut f = start(
        &[],
        ServerOptions {
            max_response_bytes: 2048,
            ..ServerOptions::default()
        },
    )
    .await;
    let table = f
        .client
        .json("list_resources", json!({"kind": "pods", "format": "json"}))
        .await;
    assert_eq!(table["truncated"], true);
    assert!(table.to_string().len() <= 2048);

    let yaml = f
        .client
        .ok(
            "describe",
            json!({"kind": "deploy", "name": "coredns", "namespace": "kube-system"}),
        )
        .await;
    let logs = f
        .client
        .ok("get_logs", json!({"pod": "crashloop", "tail_lines": 500}))
        .await;
    assert!(logs.starts_with("…[truncated:"), "{logs}");
    assert!(logs.len() <= 2048);
    assert!(yaml.len() <= 2048 + 64);

    // Resources are capped the same way.
    let (kinds, _) = f.client.resource(KINDS).await.unwrap();
    let kinds: Value = serde_json::from_str(&kinds).unwrap();
    assert_eq!(kinds["truncated"], true);
    assert!(kinds.to_string().len() <= 2048);
    let (yaml, _) = f
        .client
        .resource("k8s://k9rs-fake/kube-system/deployments.apps/coredns")
        .await
        .unwrap();
    assert!(yaml.len() <= 2048 + 64, "{}", yaml.len());
}

#[tokio::test]
async fn unreachable_cluster_is_a_tool_error_not_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kubeconfig");
    k9rs_fakeapi::write_kubeconfig(&path, "http://127.0.0.1:1").unwrap();
    let server = McpServer::new(
        Kubeconfigs::load(&[path]).unwrap(),
        ServerOptions {
            connect_timeout: Duration::from_secs(2),
            ..ServerOptions::default()
        },
    )
    .unwrap();
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        let _ = server.serve(theirs).await.unwrap().waiting().await;
    });
    let (read, write) = tokio::io::split(ours);
    let mut c = Client {
        write,
        read: BufReader::new(read).lines(),
        next_id: 0,
    };
    c.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}),
    )
    .await;
    c.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
    c.ok("list_contexts", json!({})).await;
    let e = c
        .call("list_resources", json!({"kind": "pods"}))
        .await
        .unwrap_err();
    assert!(e.starts_with("Unavailable:"), "{e}");
}

impl Client {
    /// The text and MIME type of a resource, or the JSON-RPC error.
    async fn resource(&mut self, uri: &str) -> Result<(String, String), Value> {
        let msg = self.request("resources/read", json!({"uri": uri})).await;
        if msg["error"].is_object() {
            return Err(msg["error"].clone());
        }
        let c = &msg["result"]["contents"][0];
        assert_eq!(c["uri"], uri);
        Ok((
            c["text"].as_str().unwrap().to_owned(),
            c["mimeType"].as_str().unwrap().to_owned(),
        ))
    }
}

#[tokio::test]
async fn resources_are_listed_and_read() {
    let mut f = start(&[], ServerOptions::default()).await;
    let list = f.client.request("resources/list", json!({})).await;
    let uris: Vec<&str> = list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        uris,
        [
            "k8s://k9rs-fake/api-resources",
            "k8s://k9rs-fake/_/namespaces"
        ]
    );
    let templates = f
        .client
        .request("resources/templates/list", json!({}))
        .await;
    let templates: Vec<&str> = templates["result"]["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uriTemplate"].as_str().unwrap())
        .collect();
    assert_eq!(
        templates,
        [
            "k8s://k9rs-fake/{namespace}/{resource}/{name}",
            "k8s://k9rs-fake/{namespace}/{resource}"
        ]
    );

    let c = &mut f.client;
    let (kinds, mime) = c.resource(KINDS).await.unwrap();
    assert_eq!(mime, "application/json");
    assert!(kinds.contains("\"deployments.apps\""), "{kinds}");

    let (namespaces, _) = c.resource("k8s://k9rs-fake/_/namespaces").await.unwrap();
    let namespaces: Value = serde_json::from_str(&namespaces).unwrap();
    assert!(column(&namespaces, "NAME").contains(&"kube-system".to_owned()));

    let (all, _) = c.resource("k8s://k9rs-fake/_/pods").await.unwrap();
    let all: Value = serde_json::from_str(&all).unwrap();
    assert!(column(&all, "NAMESPACE").contains(&"kube-system".to_owned()));

    let (deploy, mime) = c
        .resource("k8s://k9rs-fake/kube-system/deployments.apps/coredns")
        .await
        .unwrap();
    assert_eq!(mime, "application/yaml");
    assert!(deploy.contains("kind: Deployment"), "{deploy}");
    assert!(!deploy.contains("managedFields"));

    let (node, _) = c
        .resource("k8s://k9rs-fake/_/nodes/k9rs-worker")
        .await
        .unwrap();
    assert!(node.contains("kind: Node"), "{node}");

    for (uri, code, part) in [
        ("k8s://k9rs-fake/default/pods/nope", -32602, "NotFound"),
        ("k8s://other/default/pods", -32602, "own context"),
        ("k8s://k9rs-fake/_/pods/db-0", -32602, "namespaced"),
        (
            "k8s://k9rs-fake/default/nodes/k9rs-worker",
            -32602,
            "cluster-scoped",
        ),
        (
            "k8s://k9rs-fake/default/pods/..%2Fsecrets",
            -32602,
            "invalid name",
        ),
        ("file:///etc/passwd", -32602, "not a resource URI"),
    ] {
        let e = c.resource(uri).await.unwrap_err();
        // -32002 is what rmcp sends older clients for a missing resource.
        assert!(e["code"] == code || e["code"] == -32002, "{uri}: {e}");
        assert!(e["message"].as_str().unwrap().contains(part), "{uri}: {e}");
    }
}

const KINDS: &str = "k8s://k9rs-fake/api-resources";

#[tokio::test]
async fn resources_never_reveal_secrets() {
    let opts = ServerOptions {
        allow_secrets: true,
        ..ServerOptions::default()
    };
    let mut f = start(&[], opts).await;
    for uri in [
        "k8s://k9rs-fake/default/secrets/db-credentials",
        "k8s://k9rs-fake/default/secrets/applied-secret",
        "k8s://k9rs-fake/default/secrets",
    ] {
        let (text, _) = f.client.resource(uri).await.unwrap();
        assert_no_secret_values(&text);
    }
}

#[tokio::test]
async fn explain_reads_the_schema() {
    let mut f = start(&[], ServerOptions::default()).await;
    let c = &mut f.client;
    let top = c.ok("explain", json!({"kind": "deploy"})).await;
    assert!(
        top.contains("KIND: Deployment") && top.contains("  spec <"),
        "{top}"
    );
    let field = c
        .ok(
            "explain",
            json!({"kind": "deploy", "field": "spec.replicas"}),
        )
        .await;
    assert!(field.contains("FIELD: spec.replicas <integer>"), "{field}");
    let e = c
        .call("explain", json!({"kind": "deploy", "field": "spec.nope"}))
        .await
        .unwrap_err();
    assert!(e.starts_with("NotFound:"), "{e}");
}

/// SEC-1: `readOnly` of the k9rs config overrules `--allow-write`, globally and
/// per context, also when it is set while the server runs.
#[tokio::test]
async fn configured_read_only_overrules_allow_write() {
    let dir = tempfile::tempdir().unwrap();
    let env =
        Env::new(Os::Linux, dir.path()).with_var("K9RS_CONFIG_DIR", dir.path().to_str().unwrap());
    let write = |file: &str, text: &str| {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let opts = || ServerOptions {
        config_env: env.clone(),
        ..writable()
    };
    let delete = json!({"kind": "configmaps", "name": "applied", "namespace": "default",
                        "confirm": true});

    // Allowed at start-up, locked while running: the call itself is refused.
    let mut f = start(&[], opts()).await;
    assert!(f.client.tool_names().await.contains(&"delete".to_owned()));
    write("config.yaml", "k9s:\n  readOnly: true\n");
    let err = f.client.call("delete", delete.clone()).await.unwrap_err();
    assert!(err.contains("read-only"), "{err}");
    assert!(
        f.audit.lock().unwrap().is_empty(),
        "{:?}",
        f.audit.lock().unwrap()
    );

    // Locked at start-up: no write tools at all. A broken file locks too.
    for global in ["k9s:\n  readOnly: true\n", "k9s: [\n"] {
        write("config.yaml", global);
        let mut f = start(&[], opts()).await;
        assert!(!f.client.tool_names().await.contains(&"delete".to_owned()));
    }

    // Per context, and a context may lift the global setting (as in the TUI).
    let context = "clusters/k9rs-fake/k9rs-fake/config.yaml";
    write("config.yaml", "k9s: {}\n");
    write(context, "k9s:\n  readOnly: true\n");
    let mut f = start(&[], opts()).await;
    assert!(!f.client.tool_names().await.contains(&"delete".to_owned()));
    write("config.yaml", "k9s:\n  readOnly: true\n");
    write(context, "k9s:\n  readOnly: false\n");
    let mut f = start(&[], opts()).await;
    assert!(f.client.tool_names().await.contains(&"delete".to_owned()));
}

/// TLS workarounds (ADR-0016) from the options and the context's file build
/// the client differently; it still reaches the (plain HTTP) fake API.
#[tokio::test]
async fn tls_workarounds_keep_the_server_working() {
    let dir = tempfile::tempdir().unwrap();
    let env =
        Env::new(Os::Linux, dir.path()).with_var("K9RS_CONFIG_DIR", dir.path().to_str().unwrap());
    let context = dir.path().join("clusters/k9rs-fake/k9rs-fake/config.yaml");
    std::fs::create_dir_all(context.parent().unwrap()).unwrap();
    std::fs::write(
        &context,
        "k9rs:\n  tls:\n    trust_exact_server_cert: true\n    allow_v1_client_cert: true\n",
    )
    .unwrap();
    let opts = ServerOptions {
        config_env: env,
        tls: k9rs_kube::TlsOptions {
            no_tls_resumption: true,
            ..k9rs_kube::TlsOptions::default()
        },
        ..ServerOptions::default()
    };
    let mut f = start(&[], opts).await;
    let text = f
        .client
        .ok("get_resource", json!({"kind": "cm", "name": "applied"}))
        .await;
    assert!(text.contains("applied"), "{text}");
}

/// A k9s configuration that was never imported into k9rs still forbids writes.
#[tokio::test]
async fn read_only_of_an_unimported_k9s_config_overrules_allow_write() {
    let home = tempfile::tempdir().unwrap();
    let env = Env::new(Os::Linux, home.path());
    let k9s = home.path().join(".config/k9s");
    std::fs::create_dir_all(&k9s).unwrap();
    std::fs::write(k9s.join("config.yaml"), "k9s:\n  readOnly: true\n").unwrap();
    let mut f = start(
        &[],
        ServerOptions {
            config_env: env,
            ..writable()
        },
    )
    .await;
    assert!(!f.client.tool_names().await.contains(&"delete".to_owned()));
    assert!(
        !home.path().join(".config/k9rs").exists(),
        "nothing written"
    );
}

/// SEC-5: `confirm` is the model's word; a namespace also needs its name.
#[tokio::test]
async fn high_blast_radius_deletes_need_the_name_repeated() {
    let mut f = start(&[], writable()).await;
    let delete = |name: Option<&str>| {
        let mut args = json!({"kind": "namespaces", "name": "default", "confirm": true});
        if let Some(n) = name {
            args["confirm_name"] = json!(n);
        }
        args
    };
    for wrong in [None, Some("kube-system")] {
        let err = f.client.call("delete", delete(wrong)).await.unwrap_err();
        assert!(err.contains("confirm_name"), "{err}");
    }
    assert!(
        f.audit.lock().unwrap().is_empty(),
        "{:?}",
        f.audit.lock().unwrap()
    );
    f.client.ok("delete", delete(Some("default"))).await;
}
