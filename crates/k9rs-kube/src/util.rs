//! Small helpers shared by the watch code.

pub(crate) use k9rs_core::json::{identity, namespace_of};
use k9rs_core::{Gvr, Scope, WatchEvent};
use kube::api::{Api, ApiResource, DynamicObject};
use kube::runtime::watcher;
use serde::Serialize;

/// An [`ApiResource`] for a [`Gvr`] (kind unknown, which watches don't need).
pub(crate) fn api_resource(gvr: &Gvr) -> ApiResource {
    ApiResource {
        group: gvr.group.clone(),
        version: gvr.version.clone(),
        api_version: gvr.api_version(),
        kind: String::new(),
        plural: gvr.resource.clone(),
    }
}

pub(crate) fn dynamic_api(client: kube::Client, gvr: &Gvr, scope: &Scope) -> Api<DynamicObject> {
    let ar = api_resource(gvr);
    match scope {
        Scope::Namespace(ns) => Api::namespaced_with(client, ns, &ar),
        Scope::Cluster | Scope::AllNamespaces => Api::all_with(client, &ar),
    }
}

pub(crate) fn to_value<K: Serialize>(obj: &K) -> serde_json::Value {
    serde_json::to_value(obj).unwrap_or(serde_json::Value::Null)
}

pub(crate) fn convert_event<K: Serialize>(ev: watcher::Event<K>) -> WatchEvent {
    match ev {
        watcher::Event::Init => WatchEvent::Init,
        watcher::Event::InitApply(o) => WatchEvent::InitApply(to_value(&o)),
        watcher::Event::InitDone => WatchEvent::InitDone,
        watcher::Event::Apply(o) => WatchEvent::Apply(to_value(&o)),
        watcher::Event::Delete(o) => WatchEvent::Delete(to_value(&o)),
    }
}

/// Replace a cache file, off the async threads.
pub(crate) async fn save_cache(path: std::path::PathBuf, bytes: Vec<u8>) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || k9rs_core::fs::write_atomic(&path, &bytes, None))
        .await
        .map_err(std::io::Error::other)?
}
