//! The optional `EV` column of tables: a mark on the rows of objects with a
//! recent `Warning` event.
//!
//! One server-filtered events watch per listed namespace, held only while a
//! table with the column is open.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{self, StreamExt};
use k9rs_core::{Action, CellValue, ColumnSpec, ConnState, Row, Scope, Timestamp, WatchEvent};
use k9rs_kube::fetch::event_time;
use kube::Client;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use crate::live::{StoreKey, TaskGuard};
use crate::pulses::WARNING_WINDOW;

/// What a marked row shows.
pub const MARK: &str = "⚠";
/// The column header.
pub const COLUMN: &str = "EV";
/// How often marks of events that grew old are taken back.
const EXPIRY: Duration = Duration::from_secs(30);

/// The objects to mark, by `(namespace, name)`.
pub type Marked = Arc<HashSet<StoreKey>>;

/// What the table task holds: the marks as they change.
pub struct EventMarks {
    /// The objects marked now.
    pub marked: watch::Receiver<Marked>,
    _task: TaskGuard,
}

/// The column's place in a table and what to mark in it.
#[derive(Debug, Clone)]
pub struct EventColumn {
    at: usize,
    /// The objects marked.
    pub marked: Marked,
}

impl EventColumn {
    /// Add the column to `cols`, after `PF` or `NAME`.
    pub fn add(cols: &mut Vec<ColumnSpec>) -> Self {
        let at = ["PF", "NAME"]
            .iter()
            .find_map(|name| cols.iter().position(|c| c.name == *name))
            .map_or(cols.len(), |i| i + 1);
        cols.insert(at, ColumnSpec::text(COLUMN));
        Self {
            at,
            marked: Marked::default(),
        }
    }

    /// Where cell `i` of a row without this column is once it is filled in.
    pub fn shifted(&self, i: usize) -> usize {
        i + usize::from(i >= self.at)
    }

    /// Insert the cell of `row`.
    pub fn fill(&self, row: &mut Row) {
        let key = (row.key.namespace.clone(), row.key.name.clone());
        let mark = if self.marked.contains(&key) { MARK } else { "" };
        row.cells
            .insert(self.at.min(row.cells.len()), CellValue::Text(mark.into()));
    }
}

/// The warnings of one namespace's watch: event name to object and time.
#[derive(Default)]
struct Warnings {
    listing: HashMap<String, (StoreKey, Timestamp)>,
    seen: HashMap<String, (StoreKey, Timestamp)>,
}

impl Warnings {
    fn entry(event: &Value) -> Option<(String, (StoreKey, Timestamp))> {
        let text = |p| event.pointer(p).and_then(Value::as_str);
        let id = text("/metadata/name")?.to_owned();
        let object = text("/involvedObject/name")?.to_owned();
        let namespace = text("/involvedObject/namespace")
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        Some((id, ((namespace, object), event_time(event)?)))
    }

    /// Absorb one event of the watch. Returns whether what was seen changed.
    fn apply(&mut self, ev: WatchEvent) -> bool {
        match ev {
            WatchEvent::Init => self.listing.clear(),
            WatchEvent::InitApply(e) => self.listing.extend(Self::entry(&e)),
            WatchEvent::InitDone => {
                self.seen = std::mem::take(&mut self.listing);
                return true;
            }
            WatchEvent::Apply(e) => {
                if let Some((id, entry)) = Self::entry(&e) {
                    self.seen.insert(id, entry);
                    return true;
                }
            }
            WatchEvent::Delete(e) => {
                return Self::entry(&e).is_some_and(|(id, _)| self.seen.remove(&id).is_some());
            }
            WatchEvent::Status(_) => {}
        }
        false
    }
}

fn marked(warnings: &[Warnings], now: Timestamp) -> HashSet<StoreKey> {
    let since = now.checked_sub(WARNING_WINDOW).unwrap_or(Timestamp::MIN);
    warnings
        .iter()
        .flat_map(|w| w.seen.values())
        .filter(|(_, at)| *at >= since)
        .map(|(key, _)| key.clone())
        .collect()
}

/// Watch the warnings about objects of `kind` in `scopes`.
pub fn watch(
    client: &Client,
    kind: &str,
    scopes: &[Scope],
    tx: UnboundedSender<Action>,
) -> EventMarks {
    let selector = format!("type=Warning,involvedObject.kind={kind}");
    let subs: Vec<_> = scopes
        .iter()
        .map(|s| {
            let namespace = match s {
                Scope::Namespace(n) => Some(n.as_str()),
                _ => None,
            };
            k9rs_kube::watch_events(client.clone(), namespace, &selector)
        })
        .collect();
    let (out, marks) = watch::channel(Marked::default());
    let task = tokio::spawn(async move {
        let mut warnings: Vec<Warnings> = subs.iter().map(|_| Warnings::default()).collect();
        let mut all = stream::select_all(subs.into_iter().enumerate().map(|(i, sub)| {
            stream::unfold(
                sub,
                |mut s| async move { s.rx.recv().await.map(|e| (e, s)) },
            )
            .map(move |e| (i, e))
            .boxed()
        }));
        let mut expiry = tokio::time::interval(EXPIRY);
        let mut told = false;
        loop {
            tokio::select! {
                ev = all.next() => {
                    let Some((i, ev)) = ev else { break };
                    if let WatchEvent::Status(ConnState::Forbidden(_)) = &ev
                        && !std::mem::replace(&mut told, true)
                    {
                        let why = "RBAC: you may not list events; no rows are marked";
                        let _ = tx.send(Action::Error(why.into()));
                    }
                    if !warnings[i].apply(ev) {
                        continue;
                    }
                }
                _ = expiry.tick() => {}
            }
            let now = marked(&warnings, Timestamp::now());
            out.send_if_modified(|old| {
                let changed = **old != now;
                if changed {
                    *old = Arc::new(now);
                }
                changed
            });
        }
        // Keep the channel open: the table keeps the marks it has.
        std::future::pending::<()>().await;
    });
    EventMarks {
        marked: marks,
        _task: TaskGuard(task),
    }
}

/// Wait for the marks to change; never returns without a watch.
pub async fn changed(marks: &mut Option<EventMarks>) -> Marked {
    let Some(m) = marks else {
        return std::future::pending().await;
    };
    if m.marked.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
    m.marked.borrow_and_update().clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_recent_warnings_mark_their_object() {
        let now: Timestamp = "2026-01-01T12:00:00Z".parse().expect("time");
        let event = |name: &str, object: &str, at: &str| {
            json!({"metadata": {"name": name}, "lastTimestamp": at,
                   "involvedObject": {"name": object, "namespace": "n"}})
        };
        let mut w = Warnings::default();
        w.apply(WatchEvent::InitApply(event(
            "a",
            "new",
            "2026-01-01T11:59:00Z",
        )));
        w.apply(WatchEvent::InitApply(event(
            "b",
            "old",
            "2026-01-01T09:00:00Z",
        )));
        assert!(w.apply(WatchEvent::InitDone));
        let key = |n: &str| (Some("n".to_owned()), n.to_owned());
        let list = [w];
        assert_eq!(marked(&list, now), HashSet::from([key("new")]));
        let [mut w] = list;
        assert!(w.apply(WatchEvent::Delete(event(
            "a",
            "new",
            "2026-01-01T11:59:00Z"
        ))));
        assert!(marked(&[w], now).is_empty());
    }

    #[test]
    fn the_column_goes_after_the_name_and_shifts_what_follows() {
        let mut cols = ["NAMESPACE", "NAME", "CPU"].map(ColumnSpec::text).to_vec();
        let column = EventColumn::add(&mut cols);
        assert_eq!(cols[2].name, COLUMN);
        assert_eq!((column.shifted(1), column.shifted(2)), (1, 3));
    }
}
