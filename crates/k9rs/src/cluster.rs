//! Thin adapters over [`k9rs_kube::fetch`] for the controller: Table fetch,
//! single object GET. All errors are strings fit for the status line.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use k9rs_core::{Gvr, Scope};
use k9rs_kube::fetch;
use k9rs_resources::ServerTable;
use kube::Client;
use serde_json::Value;
use tokio::time::Instant;

/// Names of the pods in `namespace` that match the label `selector`.
pub async fn pod_names(
    client: &Client,
    namespace: &str,
    selector: &str,
) -> Result<Vec<String>, String> {
    let v = fetch::fetch_table(client, &Gvr::pods(), Some(namespace), Some(selector), None)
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

/// List `gvr` in `scope` as a server-side `Table` (printer columns), restricted
/// by the server to the field selector `fields` (empty = all).
pub async fn fetch_table(
    client: &Client,
    gvr: &Gvr,
    scope: &Scope,
    fields: &str,
) -> Result<ServerTable, String> {
    let v = fetch::fetch_table(client, gvr, ns_of(scope), None, Some(fields))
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
    fields: &str,
) -> Result<ServerTable, String> {
    let lists = scopes.iter().map(|s| fetch_table(client, gvr, s, fields));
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

/// The server `Table` lists of one connection, shared between the views that
/// show the same one: however often the objects change, a table is listed at
/// most once per interval.
#[derive(Debug, Default)]
pub struct TableCache {
    entries: Mutex<HashMap<String, Weak<SharedTable>>>,
}

impl TableCache {
    /// The shared entry of this list. It lives as long as a view holds it.
    pub fn entry(&self, gvr: &Gvr, scopes: &[Scope], fields: &str) -> Arc<SharedTable> {
        let key = format!("{gvr} {scopes:?} {fields}");
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, e| e.strong_count() > 0);
        if let Some(entry) = entries.get(&key).and_then(Weak::upgrade) {
            return entry;
        }
        let entry = Arc::new(SharedTable::default());
        entries.insert(key, Arc::downgrade(&entry));
        entry
    }
}

/// The shortest interval between two lists of one table.
pub const TABLE_REFETCH: Duration = Duration::from_millis(500);
/// The longest one: a list that takes long is repeated less often.
const TABLE_REFETCH_MAX: Duration = Duration::from_mins(1);

/// One table of the [`TableCache`].
#[derive(Debug, Default)]
pub struct SharedTable {
    last: tokio::sync::Mutex<Option<Listing>>,
}

#[derive(Debug)]
struct Listing {
    started: Instant,
    gap: Duration,
    /// Kept only while another view may want it.
    result: Option<Result<Arc<ServerTable>, String>>,
}

/// What [`SharedTable::get`] has for a view.
#[derive(Debug)]
pub enum Listed {
    /// A list that began after the change: nothing is outstanding.
    Fresh(Result<Arc<ServerTable>, String>),
    /// An older one, for a view that shows nothing yet; ask again later.
    Stale(Arc<ServerTable>),
    /// Too soon to list again; ask again later.
    Later,
}

impl SharedTable {
    /// The table as of `changed`, when this view learnt of a change. `fetch` is
    /// called only if no other view has listed since, and the interval (at
    /// least [`TABLE_REFETCH`], four times the last list's duration) has passed.
    /// `empty` says that the view has no rows yet.
    pub async fn get<F>(
        self: &Arc<Self>,
        changed: Instant,
        empty: bool,
        fetch: impl FnOnce() -> F,
    ) -> Listed
    where
        F: Future<Output = Result<ServerTable, String>>,
    {
        let mut last = self.last.lock().await;
        if let Some(l) = &*last {
            if l.started >= changed
                && let Some(result) = &l.result
            {
                return Listed::Fresh(result.clone());
            }
            let kept = l.result.as_ref().and_then(|r| r.as_ref().ok());
            if l.started.elapsed() < l.gap && (!empty || kept.is_some()) {
                return match kept {
                    Some(t) if empty => Listed::Stale(Arc::clone(t)),
                    _ => Listed::Later,
                };
            }
        }
        let started = Instant::now();
        let result = fetch().await.map(Arc::new);
        *last = Some(Listing {
            started,
            gap: (started.elapsed() * 4).clamp(TABLE_REFETCH, TABLE_REFETCH_MAX),
            result: (Arc::strong_count(self) > 1).then(|| result.clone()),
        });
        Listed::Fresh(result)
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(start_paused = true)]
    async fn views_of_a_table_share_one_list_per_interval() {
        let cache = TableCache::default();
        let scopes = [Scope::AllNamespaces];
        let a = cache.entry(&Gvr::pods(), &scopes, "");
        let b = cache.entry(&Gvr::pods(), &scopes, "");
        assert!(Arc::ptr_eq(&a, &b));
        let lists = AtomicUsize::new(0);
        let list = || async {
            lists.fetch_add(1, Ordering::SeqCst);
            serde_json::from_value(serde_json::json!({"columnDefinitions": [], "rows": []}))
                .map_err(|e| e.to_string())
        };
        let changed = Instant::now();
        assert!(matches!(
            a.get(changed, true, list).await,
            Listed::Fresh(Ok(_))
        ));
        // The other view learnt of the same change: it gets the same list.
        assert!(matches!(
            b.get(changed, true, list).await,
            Listed::Fresh(Ok(_))
        ));
        assert_eq!(lists.load(Ordering::SeqCst), 1);
        // Changes within the interval wait for its end, then list once.
        tokio::time::advance(Duration::from_millis(10)).await;
        let changed = Instant::now();
        for view in [&a, &b] {
            assert!(matches!(
                view.get(changed, false, list).await,
                Listed::Later
            ));
        }
        assert!(matches!(b.get(changed, true, list).await, Listed::Stale(_)));
        tokio::time::advance(TABLE_REFETCH).await;
        for view in [&a, &b] {
            assert!(matches!(
                view.get(changed, false, list).await,
                Listed::Fresh(_)
            ));
        }
        assert_eq!(lists.load(Ordering::SeqCst), 2);
        // Gone with its last view.
        drop((a, b));
        let again = cache.entry(&Gvr::pods(), &scopes, "");
        assert!(again.last.lock().await.is_none());
    }
}
