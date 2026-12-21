//! Raw API helpers the data plane does not (yet) provide: Table fetch, single
//! object GET, event lists. All errors are strings fit for the status line.

use k9rs_core::{Gvr, Scope};
use k9rs_resources::ServerTable;
use kube::Client;
use serde_json::Value;

/// Path of the collection of `gvr` in `scope` (no trailing slash, no query).
pub fn list_path(gvr: &Gvr, scope: &Scope) -> String {
    let prefix = if gvr.is_core() {
        format!("/api/{}", gvr.version)
    } else {
        format!("/apis/{}/{}", gvr.group, gvr.version)
    };
    match scope {
        Scope::Namespace(ns) => format!("{prefix}/namespaces/{ns}/{}", gvr.resource),
        Scope::Cluster | Scope::AllNamespaces => format!("{prefix}/{}", gvr.resource),
    }
}

async fn get_text(client: &Client, uri: &str, accept: Option<&str>) -> Result<String, String> {
    let mut b = http::Request::get(uri);
    if let Some(a) = accept {
        b = b.header(http::header::ACCEPT, a);
    }
    let req = b.body(Vec::new()).map_err(|e| e.to_string())?;
    client.request_text(req).await.map_err(|e| e.to_string())
}

/// List `gvr` in `scope` as a server-side `Table` (printer columns).
pub async fn fetch_table(client: &Client, gvr: &Gvr, scope: &Scope) -> Result<ServerTable, String> {
    let uri = format!("{}?includeObject=Metadata", list_path(gvr, scope));
    let text = get_text(
        client,
        &uri,
        Some("application/json;as=Table;g=meta.k8s.io;v=v1"),
    )
    .await?;
    serde_json::from_str(&text).map_err(|e| format!("bad Table response: {e}"))
}

/// GET one object.
pub async fn fetch_object(
    client: &Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    name: &str,
) -> Result<Value, String> {
    let scope = namespace.map_or(Scope::Cluster, |n| Scope::Namespace(n.to_owned()));
    let text = get_text(client, &format!("{}/{name}", list_path(gvr, &scope)), None).await?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn encode(s: &str) -> String {
    s.replace('%', "%25")
        .replace('=', "%3D")
        .replace(',', "%2C")
        .replace(' ', "%20")
}

/// Events whose `involvedObject` is `name` (of `kind`, when known).
pub async fn fetch_events(
    client: &Client,
    kind: Option<&str>,
    namespace: Option<&str>,
    name: &str,
) -> Result<Vec<Value>, String> {
    let mut sel = format!("involvedObject.name={name}");
    if let Some(k) = kind.filter(|k| !k.is_empty()) {
        sel.push_str(&format!(",involvedObject.kind={k}"));
    }
    let scope = namespace.map_or(Scope::AllNamespaces, |n| Scope::Namespace(n.to_owned()));
    let uri = format!(
        "{}?fieldSelector={}",
        list_path(&Gvr::events(), &scope),
        encode(&sel)
    );
    let text = get_text(client, &uri, None).await?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(v.get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            list_path(&Gvr::pods(), &Scope::Namespace("a".into())),
            "/api/v1/namespaces/a/pods"
        );
        assert_eq!(
            list_path(&Gvr::deployments(), &Scope::AllNamespaces),
            "/apis/apps/v1/deployments"
        );
        assert_eq!(list_path(&Gvr::nodes(), &Scope::Cluster), "/api/v1/nodes");
    }

    #[test]
    fn field_selector_is_encoded() {
        assert_eq!(encode("a=b,c=d"), "a%3Db%2Cc%3Dd");
    }
}
