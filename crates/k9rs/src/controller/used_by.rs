//! `u`, k9s' *used by*: the workloads that use an object, as a table whose
//! rows lead to them.

use k9rs_core::json::str_at;
use k9rs_core::{Action, ColumnSpec, Gvr, Scope};
use k9rs_kube::fetch::{collection_path, get_json};
use k9rs_resources::usedby::{referrer_kinds, uses};
use serde_json::Value;

use super::{AppController, Special};
use crate::drill::RowFilter;

/// One user: its kind, namespace and name.
type User = (Gvr, String, String);

/// What was found, and the kinds that could not be read.
struct Found {
    users: Vec<User>,
    failed: Vec<String>,
}

async fn scan(client: kube::Client, namespace: Option<String>, target: Gvr, name: String) -> Found {
    let lists = referrer_kinds().map(|gvr| {
        let (client, namespace) = (client.clone(), namespace.clone());
        async move {
            let path = collection_path(&gvr, namespace.as_deref());
            let list = get_json(&client, &path, &[], None).await;
            (gvr, list)
        }
    });
    let mut found = Found {
        users: Vec::new(),
        failed: Vec::new(),
    };
    for (gvr, list) in futures::future::join_all(lists).await {
        let items = match list {
            Ok(list) => list,
            Err(e) => {
                found.failed.push(format!("{}: {e}", gvr.resource));
                continue;
            }
        };
        let items = items.get("items").and_then(Value::as_array);
        for obj in items.into_iter().flatten() {
            if uses(&gvr.resource, obj, &target.resource, &name) {
                let at = |p| str_at(obj, p).unwrap_or_default().to_owned();
                found
                    .users
                    .push((gvr.clone(), at("/metadata/namespace"), at("/metadata/name")));
            }
        }
    }
    found
}

impl AppController {
    /// `u` on `obj` of kind `target`: list what uses it.
    pub(super) fn used_by(&mut self, target: &Gvr, obj: &Value) {
        let Some(client) = self.live.as_ref().map(|l| l.session.client().clone()) else {
            return;
        };
        let name = str_at(obj, "/metadata/name").unwrap_or_default().to_owned();
        // A PriorityClass is used from every namespace.
        let namespace = str_at(obj, "/metadata/namespace").map(str::to_owned);
        self.act(Action::Status(format!("looking for users of {name}…")));
        let get = scan(client, namespace, target.clone(), name.clone());
        self.fetch(get, move |c, found| {
            Box::pin(async move { c.show_users(&name, found) })
        });
    }

    fn show_users(&mut self, name: &str, found: Found) {
        let Found { users, failed } = found;
        if !failed.is_empty() {
            self.err(format!("not all could be searched; {}", failed.join("; ")));
        }
        if users.is_empty() {
            if failed.is_empty() {
                self.act(Action::Status(format!("no references found for {name}")));
            }
            return;
        }
        let rows = users
            .into_iter()
            .map(|(gvr, ns, user)| {
                let kind = gvr.resource.clone();
                (format!("{gvr}|{ns}/{user}"), vec![ns, user, kind])
            })
            .collect();
        let cols = ["NAMESPACE", "NAME", "KIND"].map(ColumnSpec::text).to_vec();
        self.push_static(&format!("used-by({name})"), Special::UsedBy, cols, rows);
    }

    /// Enter on a row of that table: the user, in its own table.
    pub(super) fn open_user(&mut self, kind: &str, namespace: &str, name: &str) {
        let Some(gvr) = referrer_kinds().into_iter().find(|g| g.to_string() == kind) else {
            return;
        };
        let filter = RowFilter::Selectors {
            labels: String::new(),
            fields: format!("metadata.name={name}"),
        };
        let scope = Scope::Namespace(namespace.to_owned());
        self.open_table(gvr, scope, filter, None, None);
    }
}
