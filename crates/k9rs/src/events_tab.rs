//! The events tab of one object (`shift-e`): a live table of the events whose
//! `involvedObject` is that object, newest first.

use std::sync::{Arc, Mutex, PoisonError};

use k9rs_core::{
    Action, Align, CellValue, ColumnKind, ColumnSpec, Delta, Gvr, Health, ObjectKey, PackedObject,
    Row, WatchEvent,
};
use k9rs_kube::Subscription;
use k9rs_kube::fetch::event_time;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::live::Store;

/// The column the tab is sorted by.
pub const SORT_COLUMN: &str = "LAST SEEN";

/// The events resource.
pub fn events_gvr() -> Gvr {
    Gvr::new("", "v1", "events")
}

/// Where to watch and what to select for the events of `obj` (of `kind`):
/// `(namespace, field selector)`.
///
/// Events are matched on `involvedObject.uid`. Kubelets record node events with
/// the node *name* as uid, so nodes (and objects without a uid) are matched on
/// kind and name. Cluster-scoped objects have their events in any namespace.
pub fn selector(kind: &str, obj: &Value) -> (Option<String>, String) {
    let meta = |p: &str| obj.pointer(p).and_then(Value::as_str).unwrap_or_default();
    let namespace = Some(meta("/metadata/namespace").to_owned()).filter(|n| !n.is_empty());
    let uid = meta("/metadata/uid");
    let selector = if uid.is_empty() || kind == "Node" {
        let name = meta("/metadata/name");
        if kind.is_empty() {
            format!("involvedObject.name={name}")
        } else {
            format!("involvedObject.kind={kind},involvedObject.name={name}")
        }
    } else {
        format!("involvedObject.uid={uid}")
    };
    (namespace, selector)
}

/// Columns of the tab.
pub fn columns() -> Vec<ColumnSpec> {
    let typed = |name: &str, kind, align| ColumnSpec {
        kind,
        align,
        ..ColumnSpec::text(name)
    };
    vec![
        typed(SORT_COLUMN, ColumnKind::Timestamp, Align::Left),
        ColumnSpec::text("TYPE"),
        ColumnSpec::text("REASON"),
        typed("COUNT", ColumnKind::Int, Align::Right),
        ColumnSpec::text("SOURCE"),
        ColumnSpec::text("MESSAGE"),
        ColumnSpec {
            wide: true,
            ..ColumnSpec::text("NAME")
        },
    ]
}

fn key(view_gvr: &Gvr, e: &Value) -> Option<ObjectKey> {
    let name = e.pointer("/metadata/name")?.as_str()?;
    let ns = e
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(ObjectKey::new(view_gvr.clone(), ns, name))
}

/// The row of one event.
pub fn row(view_gvr: &Gvr, e: &Value) -> Option<Row> {
    let text = |paths: &[&str]| {
        paths
            .iter()
            .find_map(|p| e.pointer(p)?.as_str().filter(|s| !s.is_empty()))
            .unwrap_or_default()
            .to_owned()
    };
    let count = ["/series/count", "/count", "/deprecatedCount"]
        .iter()
        .find_map(|p| e.pointer(p)?.as_i64())
        .unwrap_or(1);
    let kind = text(&["/type"]);
    let health = if kind == "Warning" {
        Health::Warn
    } else {
        Health::Ok
    };
    let message = text(&["/message", "/note"]).replace('\n', " ");
    Some(Row {
        key: key(view_gvr, e)?,
        cells: vec![
            event_time(e).map_or(CellValue::Missing, CellValue::Timestamp),
            CellValue::Text(kind),
            CellValue::Text(text(&["/reason"])),
            CellValue::Int(count),
            CellValue::Text(text(&["/source/component", "/reportingComponent"])),
            CellValue::Text(message),
            CellValue::Text(text(&["/metadata/name"])),
        ],
        health,
        labels: k9rs_core::Labels::default(),
    })
}

/// Feed the view from the watch until it ends (or the task is aborted). The
/// events are kept in `store`, so `y` and `d` work on them.
pub async fn run(
    view_gvr: Gvr,
    mut sub: Subscription,
    store: Arc<Mutex<Store>>,
    tx: UnboundedSender<Action>,
) {
    let _ = tx.send(Action::SetColumns(view_gvr.clone(), columns()));
    let mut init: Option<Vec<Value>> = None;
    let put = |e: Value| {
        let name = e.pointer("/metadata/name").and_then(Value::as_str)?;
        let ns = e.pointer("/metadata/namespace").and_then(Value::as_str);
        let at = (ns.map(str::to_owned), name.to_owned());
        let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
        let row = row(&view_gvr, &e);
        store.insert(at, Arc::new(PackedObject::new(&e)?));
        row
    };
    while let Some(ev) = sub.rx.recv().await {
        let delta = match ev {
            WatchEvent::Init => {
                init = Some(Vec::new());
                continue;
            }
            WatchEvent::InitApply(e) => {
                if let Some(buffer) = &mut init {
                    buffer.push(e);
                }
                continue;
            }
            WatchEvent::InitDone => {
                store.lock().unwrap_or_else(PoisonError::into_inner).clear();
                let events = init.take().unwrap_or_default();
                Delta::reset(events.into_iter().filter_map(&put))
            }
            WatchEvent::Apply(e) => Delta::upsert(put(e)),
            WatchEvent::Delete(e) => {
                let Some(k) = key(&view_gvr, &e) else {
                    continue;
                };
                store
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&(k.namespace.clone(), k.name.clone()));
                Delta::Delete(vec![k])
            }
            WatchEvent::Status(c) => {
                if let k9rs_core::ConnState::Failed(why) | k9rs_core::ConnState::Forbidden(why) = &c
                {
                    let _ = tx.send(Action::Error(format!("cannot watch events: {why}")));
                }
                let _ = tx.send(Action::ViewConn(view_gvr.clone(), c));
                continue;
            }
        };
        if tx
            .send(Action::TableDelta(view_gvr.clone(), delta))
            .is_err()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selects_by_uid_except_for_nodes() {
        let pod = json!({"metadata": {"name": "web", "namespace": "a", "uid": "u1"}});
        assert_eq!(
            selector("Pod", &pod),
            (Some("a".into()), "involvedObject.uid=u1".into())
        );
        let node = json!({"metadata": {"name": "n1", "uid": "u2"}});
        assert_eq!(
            selector("Node", &node),
            (
                None,
                "involvedObject.kind=Node,involvedObject.name=n1".into()
            )
        );
    }

    #[test]
    fn rows_carry_typed_time_and_count_and_flag_warnings() {
        let e = json!({"metadata": {"name": "e1", "namespace": "a"}, "type": "Warning",
            "reason": "BackOff", "message": "restarting\nfailed container",
            "lastTimestamp": "2026-01-02T03:04:05Z", "count": 7,
            "source": {"component": "kubelet"}});
        let r = row(&events_gvr(), &e).unwrap();
        assert!(matches!(r.cells[0], CellValue::Timestamp(_)));
        assert_eq!(r.cells[3], CellValue::Int(7));
        assert_eq!(
            r.cells[5],
            CellValue::Text("restarting failed container".into())
        );
        assert_eq!(r.health, Health::Warn);
    }
}
