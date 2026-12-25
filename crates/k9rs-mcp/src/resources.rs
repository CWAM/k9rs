//! MCP resources: read-only views of the cluster addressed by URI.
//!
//! ```text
//! k8s://<context>/api-resources                        the kinds the cluster serves (JSON)
//! k8s://<context>/<namespace>/<resource>               objects of one kind (JSON table)
//! k8s://<context>/<namespace>/<resource>/<name>        one object (YAML)
//! ```
//!
//! `<namespace>` is `_` for cluster-scoped kinds, and for "all namespaces" in
//! a listing. `<resource>` is anything the tools accept as `kind`; the
//! canonical form is `pods` or `deployments.apps`. Segments are
//! percent-encoded. Reads go through the same code as the tools, so the same
//! redaction, RBAC and size limit apply. Secret values are never revealed
//! here, whatever the server flags say.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use rmcp::ErrorData;
use rmcp::model::{ReadResourceResult, Resource, ResourceContents, ResourceTemplate};
use serde_json::json;

use crate::error::ToolError;
use crate::read::{self, GetArgs, ListArgs, ObjectFormat};
use crate::server::McpServer;

const SCHEME: &str = "k8s://";
/// Namespace segment of cluster-scoped objects and all-namespace listings.
const NO_NAMESPACE: &str = "_";
const API_RESOURCES: &str = "api-resources";
const YAML: &str = "application/yaml";
const JSON: &str = "application/json";

/// What a context name may contain unencoded.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn base(s: &McpServer) -> Option<String> {
    let context = s.context_name()?;
    Some(format!("{SCHEME}{}", utf8_percent_encode(context, SEGMENT)))
}

/// The fixed entry points; objects are reached through [`templates`]. Needs no
/// cluster access.
pub(crate) fn list(s: &McpServer) -> Vec<Resource> {
    let Some(base) = base(s) else {
        return Vec::new();
    };
    vec![
        Resource::new(format!("{base}/{API_RESOURCES}"), API_RESOURCES)
            .with_description("Resource types this cluster serves")
            .with_mime_type(JSON),
        Resource::new(format!("{base}/{NO_NAMESPACE}/namespaces"), "namespaces")
            .with_description("Namespaces of the cluster")
            .with_mime_type(JSON),
    ]
}

pub(crate) fn templates(s: &McpServer) -> Vec<ResourceTemplate> {
    let Some(base) = base(s) else {
        return Vec::new();
    };
    vec![
        ResourceTemplate::new(
            format!("{base}/{{namespace}}/{{resource}}/{{name}}"),
            "object",
        )
        .with_description(
            "One object as YAML, Secret values redacted. namespace is _ for cluster-scoped \
                 kinds; resource is e.g. pods or deployments.apps",
        )
        .with_mime_type(YAML),
        ResourceTemplate::new(format!("{base}/{{namespace}}/{{resource}}"), "objects")
            .with_description("Objects of one type as a table. namespace _ means all namespaces")
            .with_mime_type(JSON),
    ]
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    ApiResources,
    Collection {
        namespace: Option<String>,
        resource: String,
    },
    Object {
        namespace: Option<String>,
        resource: String,
        name: String,
    },
}

/// Split a URI into the context it names and what it asks for.
fn parse(uri: &str) -> Result<(String, Target), ToolError> {
    let bad = || ToolError::Invalid(format!("not a resource URI: {uri:?}"));
    let parts = uri
        .strip_prefix(SCHEME)
        .ok_or_else(bad)?
        .split('/')
        .map(|p| match percent_decode_str(p).decode_utf8() {
            Ok(p) if !p.is_empty() => Ok(p.into_owned()),
            _ => Err(bad()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let namespace = |ns: &str| (ns != NO_NAMESPACE).then(|| ns.to_owned());
    let mut parts = parts.into_iter();
    let context = parts.next().ok_or_else(bad)?;
    let rest: Vec<String> = parts.collect();
    let target = match rest.as_slice() {
        [index] if index == API_RESOURCES => Target::ApiResources,
        [ns, resource] => Target::Collection {
            namespace: namespace(ns),
            resource: resource.clone(),
        },
        [ns, resource, name] => Target::Object {
            namespace: namespace(ns),
            resource: resource.clone(),
            name: name.clone(),
        },
        _ => return Err(bad()),
    };
    Ok((context, target))
}

async fn api_resources(s: &McpServer) -> Result<String, ToolError> {
    let discovery = s.cluster().await?.discovery().await;
    let rows = discovery
        .iter()
        .filter(|(_, info)| info.preferred)
        .map(|(gvr, info)| {
            let resource = if gvr.group.is_empty() {
                gvr.resource.clone()
            } else {
                format!("{}.{}", gvr.resource, gvr.group)
            };
            json!({"resource": resource, "kind": info.kind, "namespaced": info.namespaced})
        })
        .collect();
    Ok(read::json_rows(s, json!({}), "resources", rows, false))
}

/// The text of `target` and its MIME type.
async fn fetch(s: &McpServer, target: Target) -> Result<(String, &'static str), ToolError> {
    match target {
        Target::ApiResources => Ok((api_resources(s).await?, JSON)),
        Target::Collection {
            namespace,
            resource,
        } => {
            let args = ListArgs {
                kind: resource,
                namespace,
                ..ListArgs::default()
            };
            Ok((read::list_resources(s, args).await?, JSON))
        }
        Target::Object {
            namespace,
            resource,
            name,
        } => {
            // A URI names exactly one object: no default namespace, and none
            // silently ignored.
            let kind = s.cluster().await?.resolve(&resource).await?;
            if kind.info.namespaced != namespace.is_some() {
                return Err(ToolError::Invalid(if kind.info.namespaced {
                    format!("{resource} is namespaced: name the namespace instead of _")
                } else {
                    format!("{resource} is cluster-scoped: use _ as the namespace")
                }));
            }
            let args = GetArgs {
                kind: resource,
                name,
                namespace,
                format: Some(ObjectFormat::Yaml),
                reveal_secrets: false,
            };
            Ok((read::get_resource(s, args).await?, YAML))
        }
    }
}

async fn read_text(s: &McpServer, uri: &str) -> Result<(String, &'static str), ToolError> {
    let (context, target) = parse(uri)?;
    if s.context_name() != Some(context.as_str()) {
        return Err(ToolError::NotFound(format!(
            "this server only serves its own context, not {context:?}"
        )));
    }
    tokio::time::timeout(s.opts.request_timeout, fetch(s, target))
        .await
        .map_err(|_| {
            ToolError::Unavailable(format!("timed out after {:?}", s.opts.request_timeout))
        })?
}

pub(crate) async fn read(s: &McpServer, uri: &str) -> Result<ReadResourceResult, ErrorData> {
    match read_text(s, uri).await {
        Ok((text, mime)) => Ok(ReadResourceResult::new(vec![
            ResourceContents::text(s.cap(text), uri).with_mime_type(mime),
        ])),
        Err(e) => {
            let message = s.cap(e.to_string());
            Err(match e {
                ToolError::NotFound(_) => ErrorData::resource_not_found(message, None),
                ToolError::Invalid(_) => ErrorData::invalid_params(message, None),
                _ => ErrorData::internal_error(message, None),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_parse() {
        let (context, target) = parse("k8s://arn%3Aaws%3Acluster%2Fdev/_/nodes/n1").unwrap();
        assert_eq!(context, "arn:aws:cluster/dev");
        assert_eq!(
            target,
            Target::Object {
                namespace: None,
                resource: "nodes".into(),
                name: "n1".into()
            }
        );
        for bad in [
            "http://c/api-resources",
            "k8s://c",
            "k8s://c/other",
            "k8s://c//pods",
            "k8s://c/ns/pods/n/more",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
