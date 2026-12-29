//! What a flow knows about the view a key was pressed in, and what RBAC
//! lets it do there.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::join_all;
use k9rs_core::{Gvr, ObjectKey};
use k9rs_kube::{AccessCache, Discovery};
use k9rs_plugin::{ClusterInfo, ScopeCtx};
use k9rs_resources::actions::{ActionDef, ActionState, available_actions};
use k9rs_resources::descriptor::Capability;
use k9rs_resources::{DataSource, Descriptor};
use kube::Client;
use serde_json::Value;

use crate::cluster;
use crate::live::Store;

// ----------------------------------------------------------------- view ctx

/// What the controller knows about the view a key was pressed in.
#[derive(Clone)]
pub struct ViewCtx {
    /// The unique GVR of the TUI view (hints are addressed by it).
    pub view_gvr: Gvr,
    /// The resource the rows are objects of.
    pub gvr: Gvr,
    /// How the resource renders; `None` for server-table fallbacks.
    pub descriptor: Option<Arc<Descriptor>>,
    /// Namespace of the view's scope, `None` for all namespaces / cluster scope.
    pub scope_ns: Option<String>,
    /// The objects the view shows.
    pub store: Arc<Mutex<Store>>,
    /// API client.
    pub client: Client,
    /// The kinds the cluster serves.
    pub discovery: Arc<Discovery>,
    /// RBAC cache.
    pub access: Arc<AccessCache>,
    /// `--readonly`.
    pub read_only: bool,
    /// Singular name from discovery (plugin scopes).
    pub singular: String,
    /// Short names from discovery plus user aliases (plugin scopes).
    pub short_names: Vec<String>,
    /// Context facts for plugin variables.
    pub cluster: ClusterInfo,
    /// False for contexts/aliases/help tables and container lists.
    pub plain: bool,
    /// Container lists: `(namespace, name)` of the pod. `gvr` is then pods and
    /// the selected row names a container.
    pub pod: Option<(String, String)>,
    /// Shell and port-forward settings.
    pub exec: crate::shell::ExecEnv,
    /// Mixed-kind views: one context per kind shown (this one is a copy of the
    /// first). Empty in every other view.
    pub peers: Arc<[ViewCtx]>,
}

impl ViewCtx {
    /// The contexts this view acts through: one per kind of a mixed view.
    pub(super) fn kinds(&self) -> &[ViewCtx] {
        if self.peers.is_empty() {
            std::slice::from_ref(self)
        } else {
            &self.peers
        }
    }

    /// The context of the kind `key` is a row of (`self` outside mixed views);
    /// `None` for a row of another view, which must not be acted on with this
    /// view's kind.
    pub(super) fn of_row(&self, key: &ObjectKey) -> Option<&ViewCtx> {
        if *key.gvr != self.view_gvr {
            return self
                .peers
                .iter()
                .find(|c| crate::multi::row_kind(&self.view_gvr, key) == Some(&c.gvr.to_string()));
        }
        if self.peers.is_empty() {
            return Some(self);
        }
        let kind = crate::multi::row_kind(&self.view_gvr, key)?;
        self.peers.iter().find(|c| c.gvr.to_string() == kind)
    }

    /// What actions are offered by: the kind's descriptor, or for a resource
    /// table without one (the server renders its columns) the generic actions
    /// that need none.
    pub(super) fn action_descriptor(&self) -> Option<Arc<Descriptor>> {
        if let Some(d) = &self.descriptor {
            return Some(d.clone());
        }
        if !self.plain {
            return None;
        }
        let namespaced = self.discovery.get(&self.gvr).is_none_or(|i| i.namespaced);
        Some(Arc::new(generic_descriptor(&self.gvr, namespaced)))
    }

    /// The whole object of a row. The store holds it only for kinds whose
    /// rows are rendered from whole objects; secrets, config maps and tables
    /// without a descriptor keep less (#4248), so those are fetched.
    pub(super) async fn object(&self, ns: Option<&str>, name: &str) -> Result<Arc<Value>, String> {
        let whole = self
            .descriptor
            .as_ref()
            .is_some_and(|d| d.source() == DataSource::Full);
        if !whole {
            let fetched = cluster::fetch_object(&self.client, &self.gvr, ns, name).await;
            return fetched.map(Arc::new);
        }
        let st = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        st.get(&(ns.map(str::to_owned), name.to_owned()))
            .map(|o| Arc::new(o.value()))
            .ok_or_else(|| {
                let at = ns.map(|n| format!("{n}/")).unwrap_or_default();
                format!("{at}{name} is gone")
            })
    }

    pub(super) fn scope_ctx(&self) -> ScopeCtx<'_> {
        // The `Display` of a GVR is the `gvr_string` plugin scopes use.
        if self.pod.is_some() {
            // k9s: a container list answers to `containers` only.
            return ScopeCtx {
                resource_plural: "containers",
                resource_singular: "container",
                short_names: &[],
                gvr_string: "",
                is_container_view: true,
            };
        }
        ScopeCtx {
            resource_plural: &self.gvr.resource,
            resource_singular: &self.singular,
            short_names: &self.short_names,
            gvr_string: "",
            is_container_view: false,
        }
    }

    /// The actions this view offers: a container list only the ones that make
    /// sense for one container (k9s `view/container.go`).
    pub(super) async fn actions(
        &self,
        desc: &Descriptor,
        ns: Option<&str>,
        read_only: bool,
    ) -> Vec<(ActionDef, ActionState)> {
        let mut acts = resolve_actions(desc, ns, read_only, &self.access).await;
        if self.pod.is_some() {
            acts.retain(|(a, _)| CONTAINER_ACTIONS.contains(&a.id));
        }
        acts
    }
}

/// What can be done to an object of a kind without a descriptor.
pub fn generic_descriptor(gvr: &Gvr, namespaced: bool) -> Descriptor {
    let mut generic = Descriptor::new(gvr.clone(), namespaced, Vec::new());
    generic.capabilities = vec![Capability::Yaml, Capability::Edit, Capability::Delete];
    generic
}

/// `(verb, gvr, namespace)` of one RBAC question.
type Question = (String, Gvr, Option<String>);

/// [`available_actions`] with real (async, cached) RBAC answers.
pub async fn resolve_actions(
    desc: &Descriptor,
    ns: Option<&str>,
    read_only: bool,
    access: &AccessCache,
) -> Vec<(ActionDef, ActionState)> {
    let asked: RefCell<Vec<Question>> = RefCell::new(Vec::new());
    let _ = available_actions(desc, ns, read_only, |v, g, n| {
        asked
            .borrow_mut()
            .push((v.to_owned(), g.clone(), n.map(str::to_owned)));
        true
    });
    let mut asked = asked.into_inner();
    asked.sort();
    asked.dedup();
    let answers = join_all(
        asked
            .iter()
            .map(|(v, g, n)| access.can_i(v, g, n.as_deref())),
    )
    .await;
    let table: HashMap<Question, bool> = asked.into_iter().zip(answers).collect();
    available_actions(desc, ns, read_only, |v, g, n| {
        table
            .get(&(v.to_owned(), g.clone(), n.map(str::to_owned)))
            .copied()
            .unwrap_or(true)
    })
}

/// Actions offered on the rows of a container list.
const CONTAINER_ACTIONS: &[&str] = &[
    "shell",
    "attach",
    "logs",
    "logs_previous",
    "port_forward",
    "debug",
    "transfer",
];

impl ViewCtx {
    pub(super) fn scope_ctx_ns(&self) -> Option<&str> {
        self.scope_ns.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_row_of_another_view_is_not_acted_on() {
        let (client, _handle) = k9rs_testkit::fake_api::mock_client();
        let ctx = ViewCtx {
            view_gvr: Gvr::new("k9rs.view", "2", "deployments"),
            gvr: Gvr::new("apps", "v1", "deployments"),
            descriptor: None,
            scope_ns: None,
            store: Arc::default(),
            discovery: Arc::new(Discovery::default()),
            access: Arc::new(AccessCache::new(client.clone())),
            client,
            read_only: false,
            singular: String::new(),
            short_names: Vec::new(),
            cluster: ClusterInfo::default(),
            plain: true,
            pod: None,
            exec: crate::shell::ExecEnv::default(),
            peers: Arc::from([]),
        };
        let row = |view: &str| ObjectKey::new(Gvr::new("k9rs.view", view, "pods"), None, "web");
        assert!(
            ctx.of_row(&row("1")).is_none(),
            "a pod name is no deployment"
        );
        let own = ObjectKey::new(ctx.view_gvr.clone(), None, "web");
        assert!(ctx.of_row(&own).is_some());
    }
}
