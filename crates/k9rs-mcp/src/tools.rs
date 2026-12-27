//! Tool names, schemas and argument parsing.

use std::sync::Arc;

use rmcp::model::{Tool, ToolAnnotations};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::read;
use crate::server::{McpServer, ServerOptions};
use crate::write::{self, Planned};

const WRITE_TOOLS: [&str; 4] = ["scale", "restart", "delete", "cordon"];

pub(crate) fn is_write(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}

fn args<T: DeserializeOwned>(v: Value) -> Result<T, ToolError> {
    serde_json::from_value(v).map_err(|e| ToolError::Invalid(e.to_string()))
}

pub(crate) async fn call(s: &McpServer, name: &str, a: Value) -> Result<String, ToolError> {
    match name {
        "list_contexts" => {
            let read::NoArgs {} = args(a)?;
            Ok(read::list_contexts(s))
        }
        "list_resources" => read::list_resources(s, args(a)?).await,
        "get_resource" => read::get_resource(s, args(a)?).await,
        "describe" => read::describe(s, args(a)?).await,
        "explain" => read::explain(s, args(a)?).await,
        "get_events" => read::get_events(s, args(a)?).await,
        "get_logs" => read::get_logs(s, args(a)?).await,
        "top_pods" => read::top_pods(s, args(a)?).await,
        "top_nodes" => read::top_nodes(s, args(a)?).await,
        "xray" => read::xray(s, args(a)?).await,
        "diff_last_applied" => read::diff_last_applied(s, args(a)?).await,
        "can_i" => read::can_i(s, args(a)?).await,
        _ => Err(unknown(name)),
    }
}

/// Check a write and prepare it, without changing anything.
pub(crate) async fn plan<'a>(
    s: &'a McpServer,
    name: &str,
    a: Value,
    asks: bool,
) -> Result<Planned<'a>, ToolError> {
    match name {
        "scale" => write::scale(s, args(a)?, asks).await,
        "restart" => write::restart(s, args(a)?, asks).await,
        "delete" => write::delete(s, args(a)?, asks).await,
        "cordon" => write::cordon(s, args(a)?, asks).await,
        _ => Err(unknown(name)),
    }
}

fn unknown(name: &str) -> ToolError {
    ToolError::Invalid(format!("unknown tool {name:?}"))
}

fn string(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

fn integer(description: &str) -> Value {
    json!({"type": "integer", "minimum": 0, "description": description})
}

fn boolean(description: &str) -> Value {
    json!({"type": "boolean", "description": description})
}

fn tool(
    name: &'static str,
    description: &'static str,
    properties: &[(&str, Value)],
    required: &[&str],
) -> Tool {
    let props: serde_json::Map<String, Value> = properties
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let mut schema = serde_json::Map::new();
    schema.insert("type".into(), "object".into());
    schema.insert("properties".into(), props.into());
    schema.insert("required".into(), json!(required));
    schema.insert("additionalProperties".into(), false.into());
    let writes = is_write(name);
    Tool::new(name, description, Arc::new(schema)).with_annotations(
        ToolAnnotations::new()
            .read_only(!writes)
            .destructive(writes),
    )
}

fn write_definitions(target: &[(&str, Value); 3]) -> [Tool; 4] {
    let [kind, name, ns] = target;
    let confirm = (
        "confirm",
        boolean(
            "Set true once the user agrees to this change. Ignored if the client can ask the \
             user itself (MCP elicitation)",
        ),
    );
    [
        tool(
            "scale",
            "Set the replica count of a workload",
            &[
                kind.clone(),
                name.clone(),
                ns.clone(),
                ("replicas", integer("Desired replicas")),
                confirm.clone(),
            ],
            &["kind", "name", "namespace", "replicas"],
        ),
        tool(
            "restart",
            "Rolling restart of a deployment, statefulset or daemonset",
            &[kind.clone(), name.clone(), ns.clone(), confirm.clone()],
            &["kind", "name", "namespace"],
        ),
        tool(
            "delete",
            "Delete one object (dependents are removed in the background)",
            &[
                kind.clone(),
                name.clone(),
                ns.clone(),
                (
                    "confirm_name",
                    string(
                        "The object's name again; needed for namespaces, nodes, CRDs, \
                         persistent volumes and cluster roles and bindings",
                    ),
                ),
                (
                    "uid",
                    string(
                        "The object's metadata.uid; another object that has taken the name \
                         since is then not deleted",
                    ),
                ),
                confirm.clone(),
            ],
            &["kind", "name"],
        ),
        tool(
            "cordon",
            "Mark a node unschedulable, or schedulable again",
            &[
                ("node", string("Node name")),
                ("uncordon", boolean("Make the node schedulable again")),
                confirm.clone(),
            ],
            &["node"],
        ),
    ]
}

/// The tools offered under `opts`.
#[expect(
    clippy::too_many_lines,
    reason = "one flat list of schemas reads better than several fragments"
)]
pub(crate) fn definitions(opts: &ServerOptions) -> Vec<Tool> {
    let kind = || {
        (
            "kind",
            string("Resource type: plural, kind or short name, e.g. pods, Deployment, svc"),
        )
    };
    let name = || ("name", string("Object name"));
    let ns = || {
        (
            "namespace",
            string("Namespace; default: the context's namespace"),
        )
    };
    let all_ns = || {
        (
            "namespace",
            string("Namespace; omit or \"*\" for all namespaces"),
        )
    };
    let limit = || ("limit", integer("Maximum rows (default 100, max 1000)"));
    let mut get = vec![
        kind(),
        name(),
        ns(),
        (
            "format",
            json!({"type": "string", "enum": ["yaml", "json"]}),
        ),
    ];
    if opts.allow_secrets {
        get.push((
            "reveal_secrets",
            boolean("Return Secret values instead of <redacted>"),
        ));
    }
    let mut tools = vec![
        tool(
            "list_contexts",
            "The kubeconfig context this server uses",
            &[],
            &[],
        ),
        tool(
            "list_resources",
            "List objects of one type as compact table rows, or as JSON objects",
            &[
                kind(),
                all_ns(),
                ("label_selector", string("e.g. app=web,tier!=db")),
                ("field_selector", string("e.g. status.phase=Running")),
                limit(),
                (
                    "format",
                    json!({"type": "string", "enum": ["table", "json"]}),
                ),
                ("wide", boolean("Include wide columns")),
            ],
            &["kind"],
        ),
        tool(
            "get_resource",
            "Get one object as YAML or JSON (Secret values redacted)",
            &get,
            &["kind", "name"],
        ),
        tool(
            "describe",
            "A kubectl-describe style summary of one object with its events",
            &[kind(), name(), ns()],
            &["kind", "name"],
        ),
        tool(
            "explain",
            "Schema documentation of a resource type or one of its fields (kubectl explain)",
            &[
                kind(),
                ("field", string("Dot path, e.g. spec.template.spec")),
            ],
            &["kind"],
        ),
        tool(
            "get_events",
            "Recent events, oldest first",
            &[
                all_ns(),
                ("involved_object", string("Object name, or Kind/name")),
                limit(),
            ],
            &[],
        ),
        tool(
            "get_logs",
            "The end of a pod's log",
            &[
                ("pod", string("Pod name")),
                (
                    "container",
                    string("Container; needed if the pod has several"),
                ),
                ns(),
                (
                    "tail_lines",
                    integer("Lines from the end (default 200, max 5000)"),
                ),
                ("since_seconds", integer("Only the last N seconds")),
                ("previous", boolean("The previous, terminated instance")),
            ],
            &["pod"],
        ),
        tool(
            "top_pods",
            "Pod CPU and memory usage (needs metrics-server), highest first",
            &[
                all_ns(),
                (
                    "sort_by",
                    json!({"type": "string", "enum": ["cpu", "memory"]}),
                ),
                limit(),
            ],
            &[],
        ),
        tool(
            "top_nodes",
            "Node CPU and memory usage (needs metrics-server), highest first",
            &[
                (
                    "sort_by",
                    json!({"type": "string", "enum": ["cpu", "memory"]}),
                ),
                limit(),
            ],
            &[],
        ),
        tool(
            "xray",
            "Tree of what an object owns, selects and references",
            &[kind(), name(), ns()],
            &["kind", "name"],
        ),
        tool(
            "diff_last_applied",
            "Diff between the kubectl last-applied configuration (-) and the live object (+)",
            &[kind(), name(), ns()],
            &["kind", "name"],
        ),
        tool(
            "can_i",
            "Ask the API server whether the current user may do something",
            &[
                ("verb", string("get, list, create, delete, patch, …")),
                (
                    "resource",
                    string("Resource type, optionally with /subresource, e.g. pods/exec"),
                ),
                ("namespace", string("Namespace; omit for cluster-wide")),
            ],
            &["verb", "resource"],
        ),
    ];
    if opts.allow_write {
        tools.extend(write_definitions(&[kind(), name(), ns()]));
    }
    tools
}
