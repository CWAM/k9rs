//! Read-only tools.

#![expect(
    clippy::many_single_char_names,
    reason = "`s` (server), `c` (cluster) and `a` (arguments) are used consistently"
)]

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

use k9rs_core::{CellValue, Gvr, ObjectKey, Quantity, Timestamp, escape_untrusted};
use k9rs_kube::rbac::review_access;
use k9rs_kube::{
    LogEnd, LogEvent, LogOptions, LogStreamer, LogTarget, MetricsClient, MetricsConfig,
    NodeMetrics, PodMetrics, fetch, fetch_openapi,
};
use k9rs_resources::explain::Schema;
use k9rs_resources::redact::redact;
use k9rs_resources::{
    Descriptor, MetricsSample, MetricsSet, OwnerGraph, RenderCtx, ServerTable, TreeNode, diff,
};
use k9rs_resources::{describe, node_usage, pod_usage};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cluster::{Cluster, Kind, METADATA_ACCEPT, check_name, stamp};
use crate::error::ToolError;
use crate::server::McpServer;

const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 1000;
const DEFAULT_TAIL: u32 = 200;
const MAX_TAIL: u32 = 5000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoArgs {}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ListFormat {
    Table,
    Json,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListArgs {
    pub(crate) kind: String,
    pub(crate) namespace: Option<String>,
    pub(crate) label_selector: Option<String>,
    pub(crate) field_selector: Option<String>,
    pub(crate) limit: Option<usize>,
    pub(crate) format: Option<ListFormat>,
    #[serde(default)]
    pub(crate) wide: bool,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ObjectFormat {
    Yaml,
    Json,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetArgs {
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) namespace: Option<String>,
    pub(crate) format: Option<ObjectFormat>,
    #[serde(default)]
    pub(crate) reveal_secrets: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ObjectArgs {
    kind: String,
    name: String,
    namespace: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExplainArgs {
    kind: String,
    field: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventArgs {
    namespace: Option<String>,
    involved_object: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LogArgs {
    pod: String,
    container: Option<String>,
    namespace: Option<String>,
    tail_lines: Option<u32>,
    since_seconds: Option<u32>,
    #[serde(default)]
    previous: bool,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SortBy {
    #[default]
    Cpu,
    Memory,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TopPodArgs {
    namespace: Option<String>,
    #[serde(default)]
    sort_by: SortBy,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TopNodeArgs {
    #[serde(default)]
    sort_by: SortBy,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanIArgs {
    verb: String,
    resource: String,
    namespace: Option<String>,
}

fn row_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

/// `None`, `""` and `"*"` mean all namespaces.
fn namespace_filter(ns: Option<&str>) -> Result<Option<&str>, ToolError> {
    match ns {
        None | Some("" | "*") => Ok(None),
        Some(ns) => {
            check_name("namespace", ns)?;
            Ok(Some(ns))
        }
    }
}

/// [`escape_untrusted`] on every string and key of `v`. JSON and YAML write
/// control characters as escapes of their own, which the client decodes back,
/// so they have to be replaced before serialising.
fn escape_strings(v: &mut Value) {
    match v {
        Value::String(s) => {
            if let Cow::Owned(visible) = escape_untrusted(s) {
                *s = visible;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(escape_strings),
        Value::Object(map) => {
            *map = std::mem::take(map)
                .into_iter()
                .map(|(k, mut v)| {
                    escape_strings(&mut v);
                    (escape_untrusted(&k).into_owned(), v)
                })
                .collect();
        }
        _ => {}
    }
}

fn to_yaml(v: &Value) -> Result<String, ToolError> {
    serde_saphyr::to_string(v).map_err(|e| ToolError::Api(format!("cannot render YAML: {e}")))
}

fn take_items(list: &mut Value) -> Vec<Value> {
    match list.get_mut("items").map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

/// `true` if the server says there is more than it sent.
fn has_more(list: &Value) -> bool {
    list.pointer("/metadata/continue")
        .and_then(Value::as_str)
        .is_some_and(|c| !c.is_empty())
}

/// Serialise `head` plus as many `rows` (under `key`) as fit the size limit, so
/// that a cut response is still valid JSON.
pub(crate) fn json_rows(
    s: &McpServer,
    mut head: Value,
    key: &str,
    mut rows: Vec<Value>,
    more: bool,
) -> String {
    // Before measuring: escaping makes text longer.
    escape_strings(&mut head);
    rows.iter_mut().for_each(escape_strings);
    // Room for the envelope itself.
    let budget = s.opts.max_response_bytes.saturating_sub(1024);
    let total = rows.len();
    let mut used = 0;
    let kept: Vec<Value> = rows
        .into_iter()
        .take_while(|r| {
            used += r.to_string().len() + 1;
            used <= budget
        })
        .collect();
    head["count"] = kept.len().into();
    head["truncated"] = (more || kept.len() < total).into();
    head[key] = kept.into();
    head.to_string()
}

/// Render rows as `columns` + `values`, dropping columns that are empty in all
/// of them.
fn table(names: Vec<String>, rows: Vec<Vec<String>>) -> (Vec<String>, Vec<Value>) {
    let keep: Vec<bool> = (0..names.len())
        .map(|i| rows.is_empty() || rows.iter().any(|r| r.get(i).is_some_and(|c| !c.is_empty())))
        .collect();
    let filter = |cells: Vec<String>| -> Vec<String> {
        cells
            .into_iter()
            .zip(&keep)
            .filter_map(|(c, k)| k.then_some(c))
            .collect()
    };
    let columns = filter(names);
    let rows = rows.into_iter().map(|r| json!(filter(r))).collect();
    (columns, rows)
}

/// Render `objects` with `desc` into column names and cell text.
fn rows_of(
    desc: &Descriptor,
    objects: &[Value],
    all_namespaces: bool,
    wide: bool,
    metrics: Option<&MetricsSet>,
) -> (Vec<String>, Vec<Value>) {
    let rc = RenderCtx {
        all_namespaces,
        metrics,
    };
    let specs = desc.column_specs(all_namespaces);
    let show: Vec<bool> = specs.iter().map(|c| wide || !c.wide).collect();
    let now = Timestamp::now();
    let pick = |cells: Vec<String>| -> Vec<String> {
        cells
            .into_iter()
            .zip(&show)
            .filter_map(|(c, s)| s.then_some(c))
            .collect()
    };
    let names = pick(specs.iter().map(|c| c.name.clone()).collect());
    let rows = desc
        .render_all(objects, &rc)
        .into_iter()
        .map(|r| pick(r.cells.iter().map(|c| c.display(now)).collect()))
        .collect();
    table(names, rows)
}

pub(crate) fn list_contexts(s: &McpServer) -> String {
    let active = s.context_name();
    let rows = s
        .kubeconfigs
        .contexts()
        .into_iter()
        // Cluster addresses and user names are not the client's business.
        .filter(|c| s.opts.all_contexts || active == Some(c.name.as_str()))
        .map(|c| {
            json!({
                "name": c.name,
                "cluster": c.cluster,
                "user": c.user,
                "namespace": c.namespace,
                "server": c.server,
                "active": active == Some(c.name.as_str()),
            })
        })
        .collect();
    json_rows(s, json!({}), "contexts", rows, false)
}

pub(crate) async fn list_resources(s: &McpServer, a: ListArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let kind = c.resolve(&a.kind).await?;
    let ns = if kind.info.namespaced {
        namespace_filter(a.namespace.as_deref())?
    } else {
        None
    };
    let limit = row_limit(a.limit);
    let limit_text = limit.to_string();
    let mut query = vec![("limit", limit_text.as_str())];
    if let Some(sel) = a.label_selector.as_deref().filter(|v| !v.is_empty()) {
        query.push(("labelSelector", sel));
    }
    if let Some(sel) = a.field_selector.as_deref().filter(|v| !v.is_empty()) {
        query.push(("fieldSelector", sel));
    }
    let path = fetch::collection_path(&kind.gvr, ns);
    let all_ns = ns.is_none() && kind.info.namespaced;
    let head = json!({"kind": kind.info.kind, "resource": kind.gvr.to_string()});

    let json_format = matches!(a.format, Some(ListFormat::Json));
    let desc = s.registry.get(&kind.gvr);
    if !json_format && desc.is_none() {
        // No descriptor: use the server's printer columns.
        query.push(("includeObject", "Metadata"));
        let v = c.get_json(&path, &query, Some(fetch::TABLE_ACCEPT)).await?;
        let more = has_more(&v);
        let mut t: ServerTable =
            serde_json::from_value(v).map_err(|e| ToolError::Api(format!("bad Table: {e}")))?;
        let more = more || t.rows.len() > limit;
        t.rows.truncate(limit);
        let desc = Descriptor::from_table_columns(
            kind.gvr.clone(),
            kind.info.namespaced,
            &t.column_definitions,
        );
        let rc = RenderCtx {
            all_namespaces: all_ns,
            metrics: None,
        };
        let specs = desc.column_specs(all_ns);
        let now = Timestamp::now();
        let visible = |i: usize| a.wide || !specs[i].wide;
        let names = (0..specs.len())
            .filter(|&i| visible(i))
            .map(|i| specs[i].name.clone())
            .collect();
        let rows = t
            .rows
            .iter()
            .filter_map(|r| desc.render_table_row(r, &rc))
            .map(|r| {
                r.cells
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| visible(*i))
                    .map(|(_, v)| v.display(now))
                    .collect()
            })
            .collect();
        let (columns, rows) = table(names, rows);
        let mut head = head;
        head["columns"] = json!(columns);
        return Ok(json_rows(s, head, "rows", rows, more));
    }

    let mut list = c.get_json(&path, &query, None).await?;
    let mut items = take_items(&mut list);
    let more = has_more(&list) || items.len() > limit;
    items.truncate(limit);
    for item in &mut items {
        stamp(item, &kind);
        redact(item, &kind.gvr, false);
    }
    match desc {
        Some(desc) if !json_format => {
            let metrics = if desc.uses_metrics() {
                metrics_for(c, &kind, ns).await
            } else {
                None
            };
            let (columns, rows) = rows_of(desc, &items, all_ns, a.wide, metrics.as_ref());
            let mut head = head;
            head["columns"] = json!(columns);
            Ok(json_rows(s, head, "rows", rows, more))
        }
        _ => Ok(json_rows(s, head, "items", items, more)),
    }
}

pub(crate) async fn get_resource(s: &McpServer, a: GetArgs) -> Result<String, ToolError> {
    if a.reveal_secrets && !s.opts.allow_secrets {
        return Err(ToolError::Forbidden(
            "reveal_secrets needs the --allow-secrets server flag".into(),
        ));
    }
    let c = s.cluster().await?;
    let kind = c.resolve(&a.kind).await?;
    let ns = kind.namespace_of(a.namespace.as_deref(), c.session.default_namespace())?;
    let mut obj = c.object(&kind, ns, &a.name).await?;
    redact(&mut obj, &kind.gvr, a.reveal_secrets);
    escape_strings(&mut obj);
    match a.format.unwrap_or(ObjectFormat::Yaml) {
        ObjectFormat::Yaml => to_yaml(&obj),
        ObjectFormat::Json => Ok(obj.to_string()),
    }
}

/// Events in `namespace` matching the involved object, oldest first.
async fn events(
    c: &Cluster,
    namespace: Option<&str>,
    kind: Option<&str>,
    name: Option<&str>,
) -> Result<Vec<Value>, ToolError> {
    if let Some(name) = name {
        check_name("object name", name)?;
    }
    if let Some(kind) = kind {
        check_name("object kind", kind)?;
    }
    Ok(fetch::list_events(c.client(), namespace, kind, name).await?)
}

fn event_table(
    s: &McpServer,
    mut items: Vec<Value>,
    all_ns: bool,
    limit: usize,
) -> Result<String, ToolError> {
    let desc = s
        .registry
        .get(&Gvr::events())
        .ok_or_else(|| ToolError::Api("no descriptor for events".into()))?;
    // Keep the newest.
    let more = items.len() > limit;
    items.drain(..items.len().saturating_sub(limit));
    let (columns, rows) = rows_of(desc, &items, all_ns, false, None);
    Ok(json_rows(
        s,
        json!({"columns": columns}),
        "rows",
        rows,
        more,
    ))
}

pub(crate) async fn get_events(s: &McpServer, a: EventArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let ns = namespace_filter(a.namespace.as_deref())?;
    let (kind, name) = match a.involved_object.as_deref() {
        None => (None, None),
        Some(o) => match o.split_once('/') {
            // Events name the kind exactly (`Pod`), so resolve `po/x` too.
            Some((k, n)) => (Some(c.resolve(k).await?.info.kind), Some(n)),
            None => (None, Some(o)),
        },
    };
    let items = events(c, ns, kind.as_deref(), name).await?;
    event_table(s, items, ns.is_none(), row_limit(a.limit))
}

pub(crate) async fn describe(s: &McpServer, a: ObjectArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let kind = c.resolve(&a.kind).await?;
    let ns = kind.namespace_of(a.namespace.as_deref(), c.session.default_namespace())?;
    // Not redacted: the describer never writes Secret values, and it needs the
    // real data to report their sizes.
    let obj = c.object(&kind, ns, &a.name).await?;
    let mut related =
        fetch::describe_related(c.client(), &kind.gvr, Some(&kind.info.kind), &obj).await;
    let older = related.events.len().saturating_sub(30);
    related.events.drain(..older);
    let now = Timestamp::now();
    // Events first: they survive if a large object is truncated.
    Ok(format!(
        "{}\n{}",
        describe::describe_events(&related, now),
        describe::describe_object(&kind.gvr, &obj, &related, now)
    ))
}

pub(crate) async fn get_logs(s: &McpServer, a: LogArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let pods = c.resolve("v1/pods").await?;
    let ns = a
        .namespace
        .as_deref()
        .unwrap_or(c.session.default_namespace());
    check_name("namespace", ns)?;
    if let Some(container) = &a.container {
        check_name("container", container)?;
    }
    // Fail with a proper NotFound/Forbidden before streaming.
    c.object(&pods, Some(ns), &a.pod).await?;
    let mut target = LogTarget::pod(ns, &a.pod);
    target.container = a.container;
    let opts = LogOptions {
        follow: false,
        previous: a.previous,
        tail_lines: Some(i64::from(
            a.tail_lines.unwrap_or(DEFAULT_TAIL).min(MAX_TAIL),
        )),
        since_seconds: a.since_seconds.map(i64::from),
        ..LogOptions::default()
    };
    let mut stream = LogStreamer::spawn(c.client(), vec![target], &opts);
    // Keep the newest lines that fit; leave room for the truncation note.
    let budget = s.opts.max_response_bytes.saturating_sub(128);
    let mut lines = std::collections::VecDeque::new();
    let (mut size, mut dropped) = (0usize, 0usize);
    while let Some(event) = stream.rx.recv().await {
        match event {
            LogEvent::Line { mut text, .. } => {
                // Before measuring: escaping makes text longer.
                if let Cow::Owned(visible) = escape_untrusted(&text) {
                    text = visible;
                }
                if text.len() >= budget {
                    let mut end = budget / 2;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text.truncate(end);
                    text.push_str("…[line truncated]");
                }
                size += text.len() + 1;
                lines.push_back(text);
                while size > budget {
                    let Some(old) = lines.pop_front() else { break };
                    size -= old.len() + 1;
                    dropped += 1;
                }
            }
            LogEvent::Status {
                state:
                    k9rs_kube::LogConn::Ended {
                        reason: LogEnd::Failed(e),
                    },
                ..
            } => return Err(ToolError::Api(e)),
            _ => {}
        }
    }
    let mut out = String::new();
    if dropped > 0 {
        let _ = writeln!(out, "…[truncated: {dropped} earlier lines omitted]");
    }
    for l in &lines {
        out.push_str(l);
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("(no log lines)");
    }
    Ok(out)
}

fn pod_entry(p: &PodMetrics) -> (ObjectKey, Vec<(String, MetricsSample)>) {
    let containers = p.containers.iter().map(|c| {
        (
            c.name.as_str(),
            c.usage.cpu.as_str(),
            c.usage.memory.as_str(),
        )
    });
    pod_usage(p.metadata.namespace.clone(), &p.metadata.name, containers)
}

fn node_entry(n: &NodeMetrics) -> (ObjectKey, MetricsSample) {
    node_usage(&n.metadata.name, &n.usage.cpu, &n.usage.memory)
}

/// Usage columns for a pod or node listing; `None` if metrics are unavailable.
async fn metrics_for(c: &Cluster, kind: &Kind, ns: Option<&str>) -> Option<MetricsSet> {
    let client = MetricsClient::new(c.client().clone(), MetricsConfig::default());
    let mut set = MetricsSet::new();
    match kind.gvr.resource.as_str() {
        "pods" => {
            for p in client.fetch_pods(ns).await.ok()?? {
                let (key, containers) = pod_entry(&p);
                set.insert_pod_containers(key, containers);
            }
        }
        "nodes" => {
            for n in client.fetch_nodes().await.ok()?? {
                let (key, usage) = node_entry(&n);
                set.insert_object(key, usage);
            }
        }
        _ => return None,
    }
    Some(set)
}

fn no_metrics() -> ToolError {
    ToolError::Unavailable(
        "metrics.k8s.io gave no data (metrics-server missing or not ready, or access denied)"
            .into(),
    )
}

fn usage_table(
    s: &McpServer,
    mut rows: Vec<(ObjectKey, MetricsSample)>,
    sort: SortBy,
    limit: Option<usize>,
) -> String {
    let value = |m: &MetricsSample| -> Quantity {
        match sort {
            SortBy::Cpu => m.cpu,
            SortBy::Memory => m.memory,
        }
    };
    rows.sort_by(|a, b| {
        value(&b.1)
            .cmp(&value(&a.1))
            .then_with(|| a.0.name.cmp(&b.0.name))
    });
    let limit = row_limit(limit);
    let more = rows.len() > limit;
    rows.truncate(limit);
    let now = Timestamp::now();
    let cells = rows
        .into_iter()
        .map(|(key, m)| {
            vec![
                key.namespace.unwrap_or_default(),
                key.name,
                CellValue::Cpu(m.cpu).display(now),
                CellValue::Memory(m.memory).display(now),
            ]
        })
        .collect();
    let names = ["NAMESPACE", "NAME", "CPU(m)", "MEMORY(MiB)"]
        .map(str::to_owned)
        .to_vec();
    let (columns, rows) = table(names, cells);
    json_rows(s, json!({"columns": columns}), "rows", rows, more)
}

pub(crate) async fn top_pods(s: &McpServer, a: TopPodArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let ns = namespace_filter(a.namespace.as_deref())?;
    let client = MetricsClient::new(c.client().clone(), MetricsConfig::default());
    let pods = client.fetch_pods(ns).await?.ok_or_else(no_metrics)?;
    let rows = pods
        .iter()
        .map(|p| {
            let (key, containers) = pod_entry(p);
            let total = containers
                .into_iter()
                .fold(MetricsSample::default(), |sum, (_, m)| sum.plus(m));
            (key, total)
        })
        .collect();
    Ok(usage_table(s, rows, a.sort_by, a.limit))
}

pub(crate) async fn top_nodes(s: &McpServer, a: TopNodeArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let client = MetricsClient::new(c.client().clone(), MetricsConfig::default());
    let nodes = client.fetch_nodes().await?.ok_or_else(no_metrics)?;
    let rows = nodes.iter().map(node_entry).collect();
    Ok(usage_table(s, rows, a.sort_by, a.limit))
}

/// What an xray looks at besides the root: `(type, metadata only)`.
const XRAY_TYPES: [(&str, bool); 12] = [
    ("v1/pods", false),
    ("apps/v1/replicasets", false),
    ("apps/v1/deployments", false),
    ("apps/v1/statefulsets", false),
    ("apps/v1/daemonsets", false),
    ("batch/v1/jobs", false),
    ("batch/v1/cronjobs", false),
    ("v1/services", false),
    ("networking.k8s.io/v1/ingresses", false),
    ("v1/serviceaccounts", false),
    ("v1/persistentvolumeclaims", false),
    // Only names are drawn, so Secret and ConfigMap payloads are never fetched.
    ("v1/secrets", true),
];

fn draw(node: &TreeNode, depth: usize, out: &mut String) {
    let edge = node
        .edge
        .map_or_else(String::new, |e| format!(" [{e:?}]").to_lowercase());
    let _ = writeln!(
        out,
        "{:indent$}{} {} ({:?}){edge}",
        "",
        node.kind,
        node.name,
        node.status,
        indent = depth * 2
    );
    for child in &node.children {
        draw(child, depth + 1, out);
    }
}

pub(crate) async fn xray(s: &McpServer, a: ObjectArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let kind = c.resolve(&a.kind).await?;
    let ns = kind.namespace_of(a.namespace.as_deref(), c.session.default_namespace())?;
    let mut root = c.object(&kind, ns, &a.name).await?;
    redact(&mut root, &kind.gvr, false);
    let root_id = root
        .pointer("/metadata/uid")
        .and_then(Value::as_str)
        .map_or_else(
            || format!("{}/{}/{}", kind.gvr.resource, ns.unwrap_or(""), a.name),
            str::to_owned,
        );
    let mut objects = vec![(kind.gvr.clone(), root)];
    let mut skipped = Vec::new();
    if let Some(ns) = ns {
        for (input, metadata_only) in XRAY_TYPES.into_iter().chain([("v1/configmaps", true)]) {
            let Ok(child) = c.resolve(input).await else {
                continue; // not served by this cluster
            };
            let path = fetch::collection_path(&child.gvr, Some(ns));
            let accept = metadata_only.then_some(METADATA_ACCEPT);
            match c.get_json(&path, &[], accept).await {
                Ok(mut list) => {
                    for mut item in take_items(&mut list) {
                        // Metadata-only items claim to be PartialObjectMetadata.
                        if let Some(map) = item.as_object_mut() {
                            map.remove("kind");
                            map.remove("apiVersion");
                        }
                        stamp(&mut item, &child);
                        redact(&mut item, &child.gvr, false);
                        objects.push((child.gvr.clone(), item));
                    }
                }
                Err(e @ ToolError::Forbidden(_)) => {
                    skipped.push(format!("{}: {e}", child.gvr.resource));
                }
                Err(e) => return Err(e),
            }
        }
    }
    let graph = OwnerGraph::build(objects.iter().map(|(g, v)| (g.clone(), v)));
    let tree = graph
        .tree_from(&root_id)
        .ok_or_else(|| ToolError::Api("cannot build the tree".into()))?;
    let mut out = String::new();
    draw(&tree, 0, &mut out);
    for line in skipped {
        let _ = writeln!(out, "(not included) {line}");
    }
    Ok(out)
}

pub(crate) async fn diff_last_applied(s: &McpServer, a: ObjectArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let kind = c.resolve(&a.kind).await?;
    let ns = kind.namespace_of(a.namespace.as_deref(), c.session.default_namespace())?;
    let mut live = c.object(&kind, ns, &a.name).await?;
    let mut applied = diff::last_applied(&live).ok_or_else(|| {
        ToolError::NotFound(format!(
            "{} has no last-applied annotation (it was not created with kubectl apply)",
            a.name
        ))
    })?;
    let ignore = diff::IgnoreList::default();
    for side in [&mut applied, &mut live] {
        redact(side, &kind.gvr, false);
        ignore.apply(side);
        escape_strings(side);
    }
    let lines = diff::diff_values(&applied, &live);
    let mut out = String::new();
    for l in &lines {
        let marker = match l.kind {
            diff::LineKind::Added => '+',
            diff::LineKind::Removed => '-',
            diff::LineKind::Context => ' ',
            diff::LineKind::Same => continue,
        };
        let _ = writeln!(out, "{marker} {}", l.text);
    }
    if out.is_empty() {
        out.push_str("no differences");
    }
    if kind.gvr.group.is_empty() && kind.gvr.resource == "secrets" {
        out.push_str("\n(Secret values are redacted, so changed values are not shown.)");
    }
    Ok(out)
}

/// `kubectl explain`: the documentation and fields of a kind, or of one of
/// its fields, from the cluster's `OpenAPI` schema.
pub(crate) async fn explain(s: &McpServer, a: ExplainArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    let kind = c.resolve(&a.kind).await?;
    let gvr = &kind.gvr;
    let doc = fetch_openapi(c.client(), gvr, None).await?;
    let schema = Schema::for_kind(Arc::new(doc), &gvr.group, &gvr.version, &kind.info.kind)
        .ok_or_else(|| {
            ToolError::NotFound(format!("no schema published for {}", kind.info.kind))
        })?;
    let path: Vec<String> = a
        .field
        .iter()
        .flat_map(|f| f.split('.'))
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    let (type_name, about) = schema.describe(&path).ok_or_else(|| {
        ToolError::NotFound(format!("{} has no field {:?}", kind.info.kind, a.field))
    })?;
    let mut out = format!("KIND: {}\nVERSION: {}\n", kind.info.kind, gvr.api_version());
    if !path.is_empty() {
        let _ = writeln!(out, "FIELD: {} <{type_name}>", path.join("."));
    }
    let _ = writeln!(out, "DESCRIPTION: {about}");
    let fields = schema.fields(&path);
    if !fields.is_empty() {
        out.push_str("FIELDS:\n");
    }
    for f in fields {
        let required = if f.required { " -required-" } else { "" };
        let _ = write!(out, "  {} <{}>{required}", f.name, f.type_name);
        if !f.enum_values.is_empty() {
            let _ = write!(out, " one of: {}", f.enum_values.join(", "));
        }
        // The first line is enough here; ask for the field to read the rest.
        if let Some(line) = f.description.lines().next() {
            let _ = write!(out, ": {line}");
        }
        out.push('\n');
    }
    Ok(out)
}

pub(crate) async fn can_i(s: &McpServer, a: CanIArgs) -> Result<String, ToolError> {
    let c = s.cluster().await?;
    // `pods/exec` is resource/subresource, but `v1/pods` is a full name.
    let (kind, subresource) = match c.resolve(&a.resource).await {
        Ok(kind) => (kind, None),
        Err(ToolError::NotFound(e)) => match a.resource.rsplit_once('/') {
            Some((resource, sub)) => (c.resolve(resource).await?, Some(sub)),
            None => return Err(ToolError::NotFound(e)),
        },
        Err(e) => return Err(e),
    };
    let ns = namespace_filter(a.namespace.as_deref())?.filter(|_| kind.info.namespaced);
    // Not `AccessCache::can_i`: it reports a failed review as "allowed", which
    // would be a wrong answer to this question.
    let gvr = match subresource {
        Some(sub) => kind
            .gvr
            .with_resource(format!("{}/{sub}", kind.gvr.resource)),
        None => kind.gvr.clone(),
    };
    let status = review_access(c.client(), &a.verb, &gvr, ns).await?;
    let mut answer = json!({
        "allowed": status.allowed,
        "reason": status.reason,
        "verb": a.verb,
        "resource": kind.gvr.to_string(),
        "subresource": subresource,
        "namespace": ns,
    });
    // The reason is the server's text.
    escape_strings(&mut answer);
    Ok(answer.to_string())
}
