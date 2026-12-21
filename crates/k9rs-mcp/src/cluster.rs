//! The lazily established connection and the few raw reads the tools need.

use std::sync::Arc;

use k9rs_core::Gvr;
use k9rs_kube::{AccessCache, ApiResourceInfo, ClusterSession, Discovery, fetch};
use kube::Client;
use serde_json::Value;
use tokio::sync::RwLock;

use crate::error::ToolError;

/// `Accept` header asking for names and metadata only (no Secret payloads).
pub(crate) const METADATA_ACCEPT: &str =
    "application/json;as=PartialObjectMetadataList;g=meta.k8s.io;v=v1";

/// One connected cluster.
pub(crate) struct Cluster {
    pub session: ClusterSession,
    pub access: AccessCache,
    discovery: RwLock<Arc<Discovery>>,
}

/// A resolved resource type.
#[derive(Debug, Clone)]
pub(crate) struct Kind {
    pub gvr: Gvr,
    pub info: ApiResourceInfo,
}

impl Kind {
    /// The namespace to address one object in: `None` for cluster-scoped
    /// kinds, else the argument or the context's default.
    pub fn namespace_of<'a>(
        &self,
        arg: Option<&'a str>,
        default: &'a str,
    ) -> Result<Option<&'a str>, ToolError> {
        if !self.info.namespaced {
            return Ok(None);
        }
        let ns = arg.unwrap_or(default);
        check_name("namespace", ns)?;
        Ok(Some(ns))
    }
}

/// Names are spliced into URL paths, so anything that could change the path
/// (and with it which resource is read) is refused.
pub(crate) fn check_name(what: &str, value: &str) -> Result<(), ToolError> {
    let ok = !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':'));
    if ok {
        Ok(())
    } else {
        Err(ToolError::Invalid(format!("invalid {what}: {value:?}")))
    }
}

impl Cluster {
    pub async fn new(session: ClusterSession) -> Result<Self, ToolError> {
        let discovery = Discovery::fetch(session.client()).await?;
        Ok(Self {
            access: AccessCache::new(session.client().clone()),
            discovery: RwLock::new(Arc::new(discovery)),
            session,
        })
    }

    pub fn client(&self) -> &Client {
        self.session.client()
    }

    /// Resolve user input (alias, kind, `group/version/plural`), re-running
    /// discovery once on a miss so that new CRDs are found.
    pub async fn resolve(&self, input: &str) -> Result<Kind, ToolError> {
        let known = self.discovery.read().await.clone();
        if let Some(k) = lookup(&known, input) {
            return Ok(k);
        }
        let fresh = Arc::new(Discovery::fetch(self.client()).await?);
        *self.discovery.write().await = fresh.clone();
        lookup(&fresh, input)
            .ok_or_else(|| ToolError::NotFound(format!("unknown resource type {input:?}")))
    }

    /// GET a JSON document.
    // TODO(phase-4): use a public k9rs_kube::fetch::get_json once it exists.
    pub async fn get_json(
        &self,
        path: &str,
        query: &[(&str, &str)],
        accept: Option<&str>,
    ) -> Result<Value, ToolError> {
        let mut uri = path.to_owned();
        for (i, (k, v)) in query.iter().enumerate() {
            uri.push(if i == 0 { '?' } else { '&' });
            uri.push_str(k);
            uri.push('=');
            uri.push_str(&fetch::encode_query(v));
        }
        let mut req = http::Request::get(uri);
        if let Some(a) = accept {
            req = req.header(http::header::ACCEPT, a);
        }
        let req = req
            .body(Vec::new())
            .map_err(|e| ToolError::Invalid(e.to_string()))?;
        let text = self.client().request_text(req).await?;
        serde_json::from_str(&text).map_err(|e| ToolError::Api(format!("bad response: {e}")))
    }

    /// GET one object, with `apiVersion` and `kind` guaranteed.
    pub async fn object(
        &self,
        kind: &Kind,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<Value, ToolError> {
        check_name("name", name)?;
        let mut obj = fetch::get_object(self.client(), &kind.gvr, namespace, name).await?;
        stamp(&mut obj, kind);
        Ok(obj)
    }
}

/// Add `apiVersion`/`kind`, which list items lack.
pub(crate) fn stamp(obj: &mut Value, kind: &Kind) {
    if let Some(map) = obj.as_object_mut() {
        map.entry("apiVersion")
            .or_insert_with(|| kind.gvr.api_version().into());
        map.entry("kind")
            .or_insert_with(|| kind.info.kind.clone().into());
    }
}

fn lookup(d: &Discovery, input: &str) -> Option<Kind> {
    let gvr = d.resolve(input)?;
    let info = d.get(&gvr)?.clone();
    Some(Kind { gvr, info })
}
