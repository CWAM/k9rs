//! The in-memory object store with a resource-version counter and a watch event log.

use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::registry::{self, Res};

/// Identity of a stored object.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    /// API group (`""` = core).
    pub group: String,
    /// Plural resource name.
    pub plural: String,
    /// Namespace (`""` for cluster-scoped).
    pub ns: String,
    /// Object name.
    pub name: String,
}

/// Kind of a watch event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvKind {
    /// Object created.
    Added,
    /// Object changed.
    Modified,
    /// Object removed.
    Deleted,
}

impl EvKind {
    /// Wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "ADDED",
            Self::Modified => "MODIFIED",
            Self::Deleted => "DELETED",
        }
    }
}

/// A change to the store.
#[derive(Debug)]
pub struct Event {
    /// Resource version assigned to the change.
    pub rv: u64,
    /// What happened.
    pub kind: EvKind,
    /// Which object.
    pub key: Key,
    /// The object after the change (before, for deletes).
    pub obj: Value,
    /// The object before a modification: a watch with selectors needs it to
    /// tell that one stopped or started matching.
    pub old: Option<Value>,
}

/// An error that renders as a Kubernetes `Status`.
#[derive(Debug, Clone)]
pub struct ApiError {
    /// HTTP status code.
    pub code: u16,
    /// Machine-readable reason (`NotFound`, `AlreadyExists`, …).
    pub reason: &'static str,
    /// Human-readable message.
    pub message: String,
}

impl ApiError {
    /// 404.
    pub fn not_found(what: impl std::fmt::Display) -> Self {
        Self {
            code: 404,
            reason: "NotFound",
            message: format!("{what} not found"),
        }
    }
    /// 400.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            code: 400,
            reason: "BadRequest",
            message: message.into(),
        }
    }
    /// 403.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            code: 403,
            reason: "Forbidden",
            message: message.into(),
        }
    }
    /// The `Status` object.
    pub fn status(&self) -> Value {
        json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {},
            "status": "Failure", "message": self.message,
            "reason": self.reason, "code": self.code,
        })
    }
}

/// How a watch begins.
#[derive(Debug)]
pub enum WatchStart {
    /// Send the current objects as `ADDED`, then follow.
    Snapshot {
        /// Current resource version.
        rv: u64,
        /// Current objects of the resource.
        items: Vec<(Key, Value)>,
        /// Live events.
        rx: broadcast::Receiver<Arc<Event>>,
    },
    /// Replay missed events, then follow.
    Replay {
        /// Events newer than the requested version.
        events: Vec<Arc<Event>>,
        /// Live events.
        rx: broadcast::Receiver<Arc<Event>>,
    },
    /// The requested version is too old (HTTP 410).
    Gone,
}

const HISTORY: usize = 20_000;
const BASE_RV: u64 = 1000;

struct Inner {
    rv: u64,
    floor: u64,
    uid: u64,
    objects: BTreeMap<Key, Value>,
    history: VecDeque<Arc<Event>>,
    crds: Vec<Res>,
}

/// The shared object store.
pub struct Store {
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Arc<Event>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

/// Current time as RFC 3339 (second precision).
pub fn now_rfc3339() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn lo(group: &str, plural: &str, ns: &str) -> Key {
    Key {
        group: group.into(),
        plural: plural.into(),
        ns: ns.into(),
        name: String::new(),
    }
}

impl Store {
    /// An empty store.
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(8192);
        Self {
            inner: Mutex::new(Inner {
                rv: BASE_RV,
                floor: BASE_RV,
                uid: 0,
                objects: BTreeMap::new(),
                history: VecDeque::new(),
                crds: vec![],
            }),
            tx,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Current resource version.
    pub fn rv(&self) -> u64 {
        self.lock().rv
    }

    /// Every served resource version (built-ins plus CRDs).
    pub fn resources(&self) -> Vec<Res> {
        let mut v = registry::builtin();
        v.extend(self.lock().crds.iter().cloned());
        v
    }

    /// Look up a served resource version.
    pub fn find(&self, group: &str, version: &str, plural: &str) -> Option<Res> {
        self.resources()
            .into_iter()
            .find(|r| r.group == group && r.version == version && r.plural == plural)
    }

    /// Look up by `apiVersion` + `kind`.
    pub fn find_kind(&self, api_version: &str, kind: &str) -> Option<Res> {
        let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
        self.resources()
            .into_iter()
            .find(|r| r.group == group && r.version == version && r.kind == kind)
    }

    /// Objects of `group`/`plural`, optionally limited to namespace `ns`.
    pub fn list(&self, group: &str, plural: &str, ns: Option<&str>) -> (u64, Vec<Value>) {
        let g = self.lock();
        (
            g.rv,
            collect(&g, group, plural, ns).map(|(_, v)| v).collect(),
        )
    }

    /// One page of at most `limit` objects that `keep` accepts, starting after the object
    /// `(namespace, name)` named by `after`. Returns the current resource
    /// version, the page and, if more objects follow, the cursor of the next page.
    /// Only the objects of the page are cloned.
    pub fn list_page(
        &self,
        group: &str,
        plural: &str,
        ns: Option<&str>,
        after: Option<(&str, &str)>,
        limit: usize,
        keep: impl Fn(&Value) -> bool,
    ) -> (u64, Vec<Value>, Option<(String, String)>) {
        let g = self.lock();
        let start = match after {
            Some((after_ns, name)) => Bound::Excluded(Key {
                group: group.into(),
                plural: plural.into(),
                ns: after_ns.into(),
                name: name.into(),
            }),
            None => Bound::Included(lo(group, plural, ns.unwrap_or(""))),
        };
        let mut rest = g
            .objects
            .range((start, Bound::Unbounded))
            .take_while(|(k, _)| {
                k.group == group && k.plural == plural && ns.is_none_or(|n| k.ns == n)
            })
            .filter(|(_, v)| keep(v));
        let mut items = Vec::new();
        let mut last = None;
        for (k, v) in rest.by_ref().take(limit) {
            last = Some((k.ns.clone(), k.name.clone()));
            items.push(v.clone());
        }
        let next = if rest.next().is_some() { last } else { None };
        (g.rv, items, next)
    }

    /// One object.
    pub fn get(&self, key: &Key) -> Option<Value> {
        self.lock().objects.get(key).cloned()
    }

    /// Add an object without emitting events (initial population). The object must carry
    /// `apiVersion` and `kind`.
    pub fn seed(&self, mut obj: Value) -> Result<(), String> {
        let api = obj["apiVersion"].as_str().unwrap_or_default().to_owned();
        let kind = obj["kind"].as_str().unwrap_or_default().to_owned();
        let res = self
            .find_kind(&api, &kind)
            .ok_or_else(|| format!("unknown kind {api}/{kind}"))?;
        let name = obj
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .ok_or("object without metadata.name")?
            .to_owned();
        let ns = if res.namespaced {
            obj.pointer("/metadata/namespace")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned()
        } else {
            String::new()
        };
        rewrite_relative(&mut obj);
        let mut g = self.lock();
        resolve_owners(&g, &ns, &mut obj);
        stamp(&mut g, &res, &ns, &name, &mut obj, true);
        let key = Key {
            group: res.group.clone(),
            plural: res.plural.clone(),
            ns,
            name,
        };
        g.objects.insert(key.clone(), obj);
        refresh_crds(&mut g, &key);
        Ok(())
    }

    /// Create an object (emits `ADDED`).
    pub fn create(&self, res: &Res, ns: Option<&str>, mut obj: Value) -> Result<Value, ApiError> {
        let mut g = self.lock();
        let ns = if res.namespaced {
            ns.map(String::from)
                .or_else(|| {
                    obj.pointer("/metadata/namespace")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_else(|| "default".into())
        } else {
            String::new()
        };
        let mut name = obj
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .map(String::from);
        if name.is_none()
            && let Some(prefix) = obj
                .pointer("/metadata/generateName")
                .and_then(Value::as_str)
        {
            g.uid += 1;
            name = Some(format!("{prefix}{}", base36(g.uid * 7919 + 13)));
        }
        let name = name.ok_or_else(|| ApiError::bad_request("metadata.name is required"))?;
        let key = Key {
            group: res.group.clone(),
            plural: res.plural.clone(),
            ns: ns.clone(),
            name: name.clone(),
        };
        if g.objects.contains_key(&key) {
            return Err(ApiError {
                code: 409,
                reason: "AlreadyExists",
                message: format!("{} \"{name}\" already exists", res.plural),
            });
        }
        stamp(&mut g, res, &ns, &name, &mut obj, false);
        Ok(commit(&mut g, &self.tx, EvKind::Added, key, obj))
    }

    /// Change an object in place with `f` (emits `MODIFIED`).
    pub fn update(
        &self,
        res: &Res,
        ns: Option<&str>,
        name: &str,
        f: impl FnOnce(&mut Value) -> Result<(), ApiError>,
    ) -> Result<Value, ApiError> {
        let key = Key {
            group: res.group.clone(),
            plural: res.plural.clone(),
            ns: ns.unwrap_or_default().into(),
            name: name.into(),
        };
        let mut g = self.lock();
        let mut obj = g
            .objects
            .get(&key)
            .cloned()
            .ok_or_else(|| ApiError::not_found(format!("{} \"{name}\"", res.plural)))?;
        let spec_before = obj.get("spec").cloned();
        f(&mut obj)?;
        // Identity fields are immutable.
        obj["metadata"]["name"] = json!(name);
        if res.namespaced {
            obj["metadata"]["namespace"] = json!(key.ns);
        }
        if obj.get("spec") != spec_before.as_ref() {
            let generation = obj
                .pointer("/metadata/generation")
                .and_then(Value::as_i64)
                .unwrap_or(1);
            obj["metadata"]["generation"] = json!(generation + 1);
        }
        Ok(commit(&mut g, &self.tx, EvKind::Modified, key, obj))
    }

    /// Remove an object (emits `DELETED`).
    pub fn delete(&self, res: &Res, ns: Option<&str>, name: &str) -> Result<Value, ApiError> {
        let key = Key {
            group: res.group.clone(),
            plural: res.plural.clone(),
            ns: ns.unwrap_or_default().into(),
            name: name.into(),
        };
        let mut g = self.lock();
        let obj = g
            .objects
            .remove(&key)
            .ok_or_else(|| ApiError::not_found(format!("{} \"{name}\"", res.plural)))?;
        Ok(commit(&mut g, &self.tx, EvKind::Deleted, key, obj))
    }

    /// Begin a watch of `group`/`plural` at resource version `since`.
    pub fn watch(&self, group: &str, plural: &str, since: Option<u64>) -> WatchStart {
        let g = self.lock();
        let rx = self.tx.subscribe();
        match since {
            None | Some(0) => WatchStart::Snapshot {
                rv: g.rv,
                items: collect(&g, group, plural, None)
                    .map(|(k, v)| (k.clone(), v))
                    .collect(),
                rx,
            },
            Some(rv) if rv < g.floor => WatchStart::Gone,
            Some(rv) => WatchStart::Replay {
                events: g.history.iter().filter(|e| e.rv > rv).cloned().collect(),
                rx,
            },
        }
    }
}

fn collect<'a>(
    g: &'a Inner,
    group: &str,
    plural: &str,
    ns: Option<&str>,
) -> impl Iterator<Item = (&'a Key, Value)> + use<'a> {
    let (group, plural) = (group.to_owned(), plural.to_owned());
    let start = lo(&group, &plural, ns.unwrap_or(""));
    let ns = ns.map(String::from);
    g.objects
        .range((Bound::Included(start), Bound::Unbounded))
        .take_while(move |(k, _)| {
            k.group == group && k.plural == plural && ns.as_ref().is_none_or(|n| &k.ns == n)
        })
        .map(|(k, v)| (k, v.clone()))
}

fn commit(
    g: &mut Inner,
    tx: &broadcast::Sender<Arc<Event>>,
    kind: EvKind,
    key: Key,
    mut obj: Value,
) -> Value {
    g.rv += 1;
    obj["metadata"]["resourceVersion"] = json!(g.rv.to_string());
    // Mirrors the real server: the delete event carries the final state.
    let old = if kind == EvKind::Deleted {
        None
    } else {
        g.objects.insert(key.clone(), obj.clone())
    };
    refresh_crds(g, &key);
    let ev = Arc::new(Event {
        rv: g.rv,
        kind,
        key,
        obj: obj.clone(),
        old,
    });
    g.history.push_back(ev.clone());
    while g.history.len() > HISTORY {
        if let Some(old) = g.history.pop_front() {
            g.floor = old.rv;
        }
    }
    // No receivers is fine.
    let _ = tx.send(ev);
    obj
}

fn refresh_crds(g: &mut Inner, key: &Key) {
    if key.plural == "customresourcedefinitions" && key.group == "apiextensions.k8s.io" {
        g.crds = collect(g, &key.group, &key.plural, None)
            .flat_map(|(_, v)| registry::from_crd(&v))
            .collect();
    }
}

/// Fill in the metadata the real server owns.
fn stamp(g: &mut Inner, res: &Res, ns: &str, name: &str, obj: &mut Value, seeding: bool) {
    g.uid += 1;
    let uid = g.uid;
    if !obj.is_object() {
        *obj = json!({});
    }
    obj["apiVersion"] = json!(res.api_version());
    obj["kind"] = json!(res.kind);
    if !obj["metadata"].is_object() {
        obj["metadata"] = json!({});
    }
    let m = &mut obj["metadata"];
    m["name"] = json!(name);
    if res.namespaced {
        m["namespace"] = json!(ns);
    }
    m["uid"] = json!(format!(
        "{:08x}-0000-4000-8000-{:012x}",
        uid.wrapping_mul(2_654_435_761) & 0xffff_ffff,
        uid
    ));
    m["generation"] = json!(1);
    let ts = match m["creationTimestamp"].as_str() {
        Some(rel) if seeding && rel.starts_with('-') => relative_ts(rel),
        Some(abs) if seeding && !abs.is_empty() => abs.to_owned(),
        _ => now_rfc3339(),
    };
    m["creationTimestamp"] = json!(ts);
    m["resourceVersion"] = json!(g.rv.to_string());
    if res.plural == "pods" && res.group.is_empty() {
        crate::synth::default_pod(obj, seeding);
    }
}

/// `-90m` → timestamp 90 minutes ago (units `s`, `m`, `h`, `d`).
fn relative_ts(rel: &str) -> String {
    let body = rel.trim_start_matches('-');
    let (num, unit) = body.split_at(body.len().saturating_sub(1));
    let n: i64 = num.parse().unwrap_or(0);
    let secs = n * match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => 1,
    };
    (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(secs))
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn base36(mut n: u64) -> String {
    const D: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";
    let mut s = String::new();
    for _ in 0..5 {
        let i = usize::try_from(n % D.len() as u64).unwrap_or(0);
        s.push(D[i] as char);
        n /= D.len() as u64;
    }
    s
}

impl Store {
    /// Keys of objects whose `ownerReferences` name `uid`.
    pub fn owned_by(&self, uid: &str) -> Vec<Key> {
        self.lock()
            .objects
            .iter()
            .filter(|(_, o)| {
                o.pointer("/metadata/ownerReferences")
                    .and_then(Value::as_array)
                    .is_some_and(|rs| rs.iter().any(|r| r["uid"] == uid))
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Delete by key (emits `DELETED`).
    pub fn delete_key(&self, key: &Key) -> Option<Value> {
        let mut g = self.lock();
        let obj = g.objects.remove(key)?;
        Some(commit(&mut g, &self.tx, EvKind::Deleted, key.clone(), obj))
    }
}

/// Fill in missing `ownerReferences[].uid` from already-seeded objects (matched by kind and
/// name in the same namespace, or cluster-wide).
fn resolve_owners(g: &Inner, ns: &str, obj: &mut Value) {
    let Some(refs) = obj
        .pointer_mut("/metadata/ownerReferences")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for r in refs {
        if r.get("uid").is_some() {
            continue;
        }
        let (kind, name) = (
            r["kind"].as_str().unwrap_or(""),
            r["name"].as_str().unwrap_or(""),
        );
        let found = g
            .objects
            .iter()
            .find(|(k, o)| k.name == name && (k.ns == ns || k.ns.is_empty()) && o["kind"] == kind);
        if let Some((_, o)) = found {
            r["uid"] = o["metadata"]["uid"].clone();
        }
    }
}

/// Replace strings like `-90m` (seconds/minutes/hours/days ago) with absolute timestamps.
fn rewrite_relative(v: &mut Value) {
    match v {
        Value::String(s) => {
            let b = s.as_bytes();
            if b.len() >= 3
                && b[0] == b'-'
                && b[1..b.len() - 1].iter().all(u8::is_ascii_digit)
                && matches!(b[b.len() - 1], b's' | b'm' | b'h' | b'd')
            {
                *s = relative_ts(s);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(rewrite_relative),
        Value::Object(m) => m.values_mut().for_each(rewrite_relative),
        _ => {}
    }
}
