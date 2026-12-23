//! Thin adapters over [`k9rs_kube::fetch`] for the controller: Table fetch,
//! single object GET, event lists. All errors are strings fit for the status line.

use k9rs_core::{Gvr, Scope};
use k9rs_kube::fetch;
use k9rs_resources::ServerTable;
use kube::Client;
use serde_json::Value;

/// Names of the pods in `namespace` that match the label `selector`.
pub async fn pod_names(
    client: &Client,
    namespace: &str,
    selector: &str,
) -> Result<Vec<String>, String> {
    let v = fetch::fetch_table(client, &Gvr::pods(), Some(namespace), Some(selector))
        .await
        .map_err(|e| e.to_string())?;
    let rows = v.get("rows").and_then(Value::as_array);
    let mut names: Vec<String> = rows
        .into_iter()
        .flatten()
        .filter_map(|r| {
            r.pointer("/object/metadata/name")
                .or_else(|| r.pointer("/cells/0"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    names.sort();
    Ok(names)
}

fn ns_of(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::Namespace(ns) => Some(ns),
        Scope::Cluster | Scope::AllNamespaces => None,
    }
}

/// List `gvr` in `scope` as a server-side `Table` (printer columns).
pub async fn fetch_table(client: &Client, gvr: &Gvr, scope: &Scope) -> Result<ServerTable, String> {
    let v = fetch::fetch_table(client, gvr, ns_of(scope), None)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_value(v).map_err(|e| format!("bad Table response: {e}"))
}

/// [`fetch_table`] over several namespaces, as one table. A namespace that
/// cannot be listed is left out; it is an error only if all of them fail.
pub async fn fetch_tables(
    client: &Client,
    gvr: &Gvr,
    scopes: &[Scope],
) -> Result<ServerTable, String> {
    let lists = scopes.iter().map(|s| fetch_table(client, gvr, s));
    let mut table: Option<ServerTable> = None;
    let mut error = None;
    for listed in futures::future::join_all(lists).await {
        match (listed, &mut table) {
            (Ok(t), Some(all)) => all.rows.extend(t.rows),
            (Ok(t), None) => table = Some(t),
            (Err(e), _) => error = Some(e),
        }
    }
    table.ok_or_else(|| error.unwrap_or_else(|| "no namespace to list".to_owned()))
}

/// GET one object.
pub async fn fetch_object(
    client: &Client,
    gvr: &Gvr,
    namespace: Option<&str>,
    name: &str,
) -> Result<Value, String> {
    fetch::get_object(client, gvr, namespace, name)
        .await
        .map_err(|e| e.to_string())
}

/// Events whose `involvedObject` is `name` (of `kind`, when known), oldest first.
pub async fn fetch_events(
    client: &Client,
    kind: Option<&str>,
    namespace: Option<&str>,
    name: &str,
) -> Result<Vec<Value>, String> {
    let kind = kind.filter(|k| !k.is_empty());
    fetch::list_events(client, namespace, kind, Some(name))
        .await
        .map_err(|e| e.to_string())
}
