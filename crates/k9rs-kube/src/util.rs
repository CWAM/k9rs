//! Small helpers shared by the watch code.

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

/// `metadata.namespace` of a raw object.
pub(crate) fn namespace_of(obj: &serde_json::Value) -> Option<&str> {
    obj.pointer("/metadata/namespace").and_then(|v| v.as_str())
}

/// `(namespace, name)` identity of a raw object.
pub(crate) fn identity(obj: &serde_json::Value) -> Option<(Option<String>, String)> {
    let name = obj.pointer("/metadata/name")?.as_str()?.to_owned();
    Some((namespace_of(obj).map(str::to_owned), name))
}
