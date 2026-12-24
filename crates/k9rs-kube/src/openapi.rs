//! The `OpenAPI` v3 documents of the API server, cached on disk.
//!
//! `/openapi/v3` lists one document per group version, each with a URL that
//! carries a hash of its content. The (small) index is always read, so that a
//! changed CRD schema is noticed; the (large) document is read again only when
//! its URL differs from the cached one.

use std::path::{Path, PathBuf};

use k9rs_core::Gvr;
use kube::Client;
use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::fetch::get_json;

/// Where documents are kept, next to the discovery cache.
#[derive(Debug, Clone)]
pub struct OpenApiCache {
    /// Cache directory.
    pub dir: PathBuf,
    /// Names the cluster (context name).
    pub cluster: String,
    /// The server's `gitVersion`: another version has other documents.
    pub server_version: String,
}

impl OpenApiCache {
    fn path(&self, group_version: &str) -> PathBuf {
        let safe: String = format!("{}-{}-{group_version}", self.cluster, self.server_version)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.dir.join(format!("openapi-{safe}.json"))
    }
}

/// The path of a group version's document in the index.
fn index_key(gvr: &Gvr) -> String {
    if gvr.group.is_empty() {
        format!("api/{}", gvr.version)
    } else {
        format!("apis/{}/{}", gvr.group, gvr.version)
    }
}

async fn load(path: &Path, url: &str) -> Option<Value> {
    let mut file: Value = serde_json::from_slice(&tokio::fs::read(path).await.ok()?).ok()?;
    (file.get("url")?.as_str()? == url).then(|| file["document"].take())
}

async fn save(path: &Path, url: &str, document: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = path.with_extension("json.tmp");
    let file = json!({"url": url, "document": document});
    tokio::fs::write(&tmp, file.to_string()).await?;
    tokio::fs::rename(&tmp, path).await
}

/// The `OpenAPI` v3 document that describes `gvr`'s group version.
///
/// # Errors
/// API errors (a server older than 1.24 has no `/openapi/v3`), and a group
/// version the server publishes no document for.
pub async fn fetch_openapi(
    client: &Client,
    gvr: &Gvr,
    cache: Option<&OpenApiCache>,
) -> Result<Value> {
    let key = index_key(gvr);
    let index = get_json(client, "/openapi/v3", &[], None).await?;
    let url = index
        .get("paths")
        .and_then(|p| p.get(&key)?.get("serverRelativeURL")?.as_str())
        .ok_or_else(|| Error::OpenApi(format!("the server publishes no schema for {key}")))?;
    // Without a hash the URL says nothing about the content.
    let cache = cache.filter(|_| url.contains("hash="));
    let path = cache.map(|c| c.path(&key));
    if let Some(path) = &path
        && let Some(document) = load(path, url).await
    {
        return Ok(document);
    }
    let document = get_json(client, url, &[], None).await?;
    if let Some(path) = &path
        && let Err(e) = save(path, url, &document).await
    {
        tracing::warn!(error = %e, path = %path.display(), "cannot write OpenAPI cache");
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;
    use k9rs_testkit::fake_api::{self, FakeServer, Reply};

    #[tokio::test]
    async fn the_document_is_read_again_only_when_its_hash_changes() {
        let (client, handle) = fake_api::mock_client();
        let hash = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let seen = std::sync::Arc::clone(&hash);
        let server = FakeServer::spawn(handle, move |r| {
            let n = seen.load(std::sync::atomic::Ordering::SeqCst);
            Reply::ok(if r.path == "/openapi/v3" {
                json!({"paths": {"apis/apps/v1": {
                    "serverRelativeURL": format!("/openapi/v3/apis/apps/v1?hash={n}")}}})
            } else {
                json!({"n": n})
            })
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = OpenApiCache {
            dir: dir.path().to_owned(),
            cluster: "kind/x".into(),
            server_version: "v1.31.0".into(),
        };
        let gvr = Gvr::deployments();
        let get = || fetch_openapi(&client, &gvr, Some(&cache));
        assert_eq!(get().await.expect("first")["n"], 1);
        assert_eq!(get().await.expect("cached")["n"], 1);
        hash.store(2, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(get().await.expect("changed")["n"], 2);
        let documents = server
            .requests()
            .iter()
            .filter(|r| r.path != "/openapi/v3")
            .count();
        assert_eq!(documents, 2);
        let pods = fetch_openapi(&client, &Gvr::pods(), None).await;
        assert!(pods.is_err());
    }
}
