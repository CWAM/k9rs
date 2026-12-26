//! [`ReflectorManager`]: shared, reference-counted watches (ADR-0001).
//!
//! * One watch per `(Gvr, ScopeKey, metadata-only)`. Subscribers get an initial
//!   snapshot from the in-memory store (no new list call) and then live events.
//! * A snapshot is delivered as `Status`, `Init`, `InitApply`*, `InitDone`. A relist
//!   (after `410 Gone`, say) is buffered and delivered the same way once complete.
//! * After the last subscriber leaves, the watch stays warm for
//!   [`ReflectorConfig::grace_period`].
//! * A namespaced subscription reuses (or starts) a cluster-wide watch and filters
//!   locally. If the cluster-wide list answers `403`, the gvr is remembered as
//!   forbidden and its namespaced subscribers move to per-namespace watches.
//! * Connection trouble surfaces as [`WatchEvent::Status`]; stored rows are kept.
//!
//! Subscriber channels are unbounded so one slow view cannot stall the others.
//! A [`SharedSubscription::recv_shared`] subscriber that lags has at most one
//! added-or-modified event per object waiting, which yields the newest version,
//! so its queue does not grow with the rate of updates. (Readers of the raw
//! [`SharedSubscription::rx`] get every event.)

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use k9rs_core::json::fill_type_meta;
use k9rs_core::{ConnState, Gvr, PackedObject, Scope, WatchEvent};
use kube::Client;
use kube::api::{Api, DynamicObject, PartialObjectMeta};
use kube::runtime::{WatchStreamExt, watcher};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::util::{api_resource, identity, namespace_of, to_value};

/// Settings of a [`ReflectorManager`].
#[derive(Debug, Clone)]
pub struct ReflectorConfig {
    /// How long a watch stays alive after its last subscriber left. Default 30 s.
    pub grace_period: Duration,
    /// Use `sendInitialEvents` streaming lists instead of paginated lists.
    /// Default `false` (older API servers don't support it).
    pub streaming_lists: bool,
    /// Serve namespaced subscribers from a cluster-wide watch when RBAC allows.
    /// Default `true`.
    pub prefer_cluster_wide: bool,
    /// How long past the retry delay a synced watch that failed must go without
    /// another error to count as live again. A watch resumed on a quiet
    /// resource says nothing, so silence is the only sign. Default 20 s, longer
    /// than a request may take to fail.
    pub recovery_quiet: Duration,
}

impl Default for ReflectorConfig {
    fn default() -> Self {
        Self {
            grace_period: Duration::from_secs(30),
            streaming_lists: false,
            prefer_cluster_wide: true,
            recovery_quiet: Duration::from_secs(20),
        }
    }
}

/// Which namespaces one shared watch covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ScopeKey {
    /// Cluster-wide (all namespaces, or a cluster-scoped kind).
    All,
    /// One namespace.
    Namespace(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WatchKey {
    gvr: Gvr,
    scope: ScopeKey,
    metadata: bool,
    /// Server-side label selector; watches with different ones are distinct.
    selector: Option<String>,
}

type ObjId = (Option<String>, String);
type SubId = u64;

struct Subscriber {
    tx: mpsc::UnboundedSender<WatchEvent>,
    /// Namespace filter when served from a cluster-wide watch.
    ns: Option<String>,
    /// Reads through [`SharedSubscription::recv_shared`]: added and modified
    /// objects are announced by identity only, not copied into the channel.
    shared: bool,
    /// Shared subscribers: objects with an `Apply` waiting in the channel.
    queued: HashSet<ObjId>,
}

/// What [`SharedSubscription::recv_shared`] yields: [`WatchEvent`] with the
/// objects of the reflector store itself instead of copies of them.
#[derive(Debug, Clone, PartialEq)]
pub enum SharedEvent {
    /// A (re)list started.
    Init,
    /// An object from the (re)list.
    InitApply(Arc<PackedObject>),
    /// The (re)list is complete.
    InitDone,
    /// An object was added or modified.
    Apply(Arc<PackedObject>),
    /// An object was deleted (last known state).
    Delete(Value),
    /// Connection state changed.
    Status(ConnState),
}

/// The store key of `obj`.
fn id_of(obj: &PackedObject) -> ObjId {
    (obj.namespace().map(str::to_owned), obj.name().to_owned())
}

/// The identity of `obj` as a value: what shared subscribers are sent instead
/// of the object. Objects are maps, so an array cannot be mistaken for one.
fn stub(obj: &PackedObject) -> Value {
    Value::Array(vec![
        obj.namespace().map_or(Value::Null, Value::from),
        Value::from(obj.name()),
    ])
}

fn stub_identity(v: &Value) -> Option<ObjId> {
    match v.as_array()?.as_slice() {
        [ns, name] => Some((ns.as_str().map(str::to_owned), name.as_str()?.to_owned())),
        _ => None,
    }
}

impl Subscriber {
    fn wants(&self, namespace: Option<&str>) -> bool {
        self.ns.as_deref().is_none_or(|f| namespace == Some(f))
    }

    fn send(&self, ev: WatchEvent) -> bool {
        self.tx.send(ev).is_ok()
    }

    /// Send an added or modified object as `event(..)`.
    fn send_object(&self, event: fn(Value) -> WatchEvent, obj: &PackedObject) -> bool {
        self.send(event(if self.shared { stub(obj) } else { obj.value() }))
    }

    /// Announce a live change. A shared subscriber that has not yet read the
    /// last announcement of this object will find the new version through it.
    fn send_apply(&mut self, obj: &PackedObject) -> bool {
        if self.shared && !self.queued.insert(id_of(obj)) {
            return !self.tx.is_closed();
        }
        self.send_object(WatchEvent::Apply, obj)
    }
}

struct Watch {
    store: HashMap<ObjId, Arc<PackedObject>>,
    pending: Option<HashMap<ObjId, Arc<PackedObject>>>,
    synced: bool,
    conn: ConnState,
    failures: u32,
    subscribers: HashMap<SubId, Subscriber>,
    pump: Option<JoinHandle<()>>,
    idle: Option<JoinHandle<()>>,
    generation: u64,
}

impl Watch {
    /// Send `ev` to every subscriber that `wants` it.
    fn broadcast(&mut self, ev: &WatchEvent, wants: impl Fn(&Subscriber) -> bool) -> bool {
        let before = self.subscribers.len();
        self.subscribers
            .retain(|_, s| !wants(s) || s.send(ev.clone()));
        self.subscribers.len() != before
    }

    /// Fan an object of a (re)list out to the subscribers that want it.
    fn broadcast_listed(&mut self, obj: &PackedObject) {
        self.subscribers
            .retain(|_, s| !s.wants(obj.namespace()) || s.send_object(WatchEvent::InitApply, obj));
    }

    /// Fan an added or modified object out to the subscribers that want it.
    fn broadcast_apply(&mut self, obj: &PackedObject) {
        self.subscribers
            .retain(|_, s| !s.wants(obj.namespace()) || s.send_apply(obj));
    }

    /// A deletion is queued after any pending `Apply` of the object, so a
    /// recreation must be announced again.
    fn forget_queued(&mut self, id: &ObjId) {
        for s in self.subscribers.values_mut() {
            s.queued.remove(id);
        }
    }

    fn set_conn(&mut self, conn: ConnState) {
        if self.conn != conn {
            self.conn = conn.clone();
            self.broadcast(&WatchEvent::Status(conn), |_| true);
        }
    }

    fn abort_tasks(&mut self) {
        if let Some(t) = self.pump.take() {
            t.abort();
        }
        if let Some(t) = self.idle.take() {
            t.abort();
        }
    }
}

#[derive(Default)]
struct State {
    watches: HashMap<WatchKey, Watch>,
    forbidden: HashSet<Gvr>,
    index: HashMap<SubId, WatchKey>,
    next_id: SubId,
}

struct Inner {
    client: Client,
    cfg: ReflectorConfig,
    state: Mutex<State>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let st = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        for w in st.watches.values_mut() {
            w.abort_tasks();
        }
    }
}

/// Owner of all shared watches of one cluster session. Cheap to clone.
/// Dropping the last clone aborts every watch task.
#[derive(Clone)]
pub struct ReflectorManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ReflectorManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReflectorManager")
            .field("watches", &self.watch_count())
            .finish_non_exhaustive()
    }
}

impl ReflectorManager {
    /// Create a manager. Watches are spawned on the current tokio runtime.
    pub fn new(client: Client, cfg: ReflectorConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                client,
                cfg,
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// Subscribe to full objects of `gvr` in `scope`.
    pub fn subscribe(&self, gvr: &Gvr, scope: &Scope) -> SharedSubscription {
        self.subscribe_inner(gvr, scope, false, None)
    }

    /// Subscribe to **metadata only** (objects carry just `apiVersion`, `kind`
    /// and `metadata`). Much cheaper for secrets, configmaps and "all kinds" views.
    pub fn subscribe_metadata(&self, gvr: &Gvr, scope: &Scope) -> SharedSubscription {
        self.subscribe_inner(gvr, scope, true, None)
    }

    /// [`subscribe_metadata`](Self::subscribe_metadata) restricted by the API
    /// server to objects matching the label `selector` (`owner=helm`).
    pub fn subscribe_metadata_selected(
        &self,
        gvr: &Gvr,
        scope: &Scope,
        selector: &str,
    ) -> SharedSubscription {
        self.subscribe_inner(gvr, scope, true, Some(selector))
    }

    /// Number of live shared watches (including warm ones in their grace period).
    pub fn watch_count(&self) -> usize {
        self.inner.lock().watches.len()
    }

    /// Number of subscribers across all watches.
    pub fn subscriber_count(&self) -> usize {
        self.inner
            .lock()
            .watches
            .values()
            .map(|w| w.subscribers.len())
            .sum()
    }

    /// Current stored objects of `gvr` visible in `scope` from an existing full
    /// watch, without subscribing. `None` if no synced watch covers it.
    pub fn snapshot(&self, gvr: &Gvr, scope: &Scope) -> Option<Vec<Arc<PackedObject>>> {
        let st = self.inner.lock();
        let (key, filter) = choose_key(&st, &self.inner.cfg, gvr, scope, false, None);
        let w = st.watches.get(&key)?;
        if !w.synced {
            return None;
        }
        Some(
            w.store
                .values()
                .filter(|o| filter.as_deref().is_none_or(|f| o.namespace() == Some(f)))
                .cloned()
                .collect(),
        )
    }

    fn subscribe_inner(
        &self,
        gvr: &Gvr,
        scope: &Scope,
        metadata: bool,
        selector: Option<&str>,
    ) -> SharedSubscription {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut st = self.inner.lock();
        let id = st.next_id;
        st.next_id += 1;
        let (key, ns) = choose_key(&st, &self.inner.cfg, gvr, scope, metadata, selector);
        let sub = Subscriber {
            tx,
            ns,
            shared: false,
            queued: HashSet::new(),
        };
        attach(&self.inner, &mut st, key, id, sub);
        drop(st);
        SharedSubscription {
            rx,
            id,
            shared: false,
            manager: Arc::downgrade(&self.inner),
        }
    }
}

/// Decide which shared watch serves `scope`, and the local namespace filter.
fn choose_key(
    st: &State,
    cfg: &ReflectorConfig,
    gvr: &Gvr,
    scope: &Scope,
    metadata: bool,
    selector: Option<&str>,
) -> (WatchKey, Option<String>) {
    let key = |scope| WatchKey {
        gvr: gvr.clone(),
        scope,
        metadata,
        selector: selector.map(str::to_owned),
    };
    match scope {
        Scope::Cluster | Scope::AllNamespaces => (key(ScopeKey::All), None),
        Scope::Namespace(ns) => {
            let all = key(ScopeKey::All);
            let one = key(ScopeKey::Namespace(ns.clone()));
            if st.watches.contains_key(&all) {
                (all, Some(ns.clone()))
            } else if st.watches.contains_key(&one)
                || st.forbidden.contains(gvr)
                || !cfg.prefer_cluster_wide
            {
                (one, None)
            } else {
                (all, Some(ns.clone()))
            }
        }
    }
}

/// Register `sub` on `key`'s watch (creating and spawning it if needed) and
/// deliver the current snapshot.
fn attach(inner: &Arc<Inner>, st: &mut State, key: WatchKey, id: SubId, sub: Subscriber) {
    let watch = st.watches.entry(key.clone()).or_insert_with(|| Watch {
        store: HashMap::new(),
        pending: None,
        synced: false,
        conn: ConnState::Connecting,
        failures: 0,
        subscribers: HashMap::new(),
        pump: Some(tokio::spawn(pump(
            Arc::downgrade(inner),
            event_stream(&inner.client, &key, inner.cfg.streaming_lists),
            key.clone(),
        ))),
        idle: None,
        generation: 0,
    });
    if let Some(t) = watch.idle.take() {
        t.abort();
    }
    watch.generation += 1;
    sub.send(WatchEvent::Status(watch.conn.clone()));
    if watch.synced {
        sub.send(WatchEvent::Init);
        for obj in watch.store.values().filter(|o| sub.wants(o.namespace())) {
            sub.send_object(WatchEvent::InitApply, obj);
        }
        sub.send(WatchEvent::InitDone);
    }
    watch.subscribers.insert(id, sub);
    st.index.insert(id, key);
}

/// Handle to a shared watch subscription. Dropping it unsubscribes.
pub struct SharedSubscription {
    /// Events in order: `Status`, then (once synced) `Init`/`InitApply`…/`InitDone`,
    /// then live events.
    pub rx: mpsc::UnboundedReceiver<WatchEvent>,
    id: SubId,
    shared: bool,
    manager: Weak<Inner>,
}

impl SharedSubscription {
    /// [`Self::rx`]`.recv()` without copying objects: added and modified
    /// objects are the very allocations of the reflector store, so a view does
    /// not hold (and a sync does not queue) a second copy of every object.
    /// An object may be newer than the event that announced it, and an object
    /// that is already gone again is skipped (its `Delete` follows).
    ///
    /// Do not mix with reading [`Self::rx`] after the first call. Cancel safe.
    pub async fn recv_shared(&mut self) -> Option<SharedEvent> {
        self.share();
        loop {
            let ev = self.rx.recv().await?;
            if let Some(ev) = self.resolve(ev) {
                return Some(ev);
            }
        }
    }

    fn share(&mut self) {
        if std::mem::replace(&mut self.shared, true) {
            return;
        }
        let Some(inner) = self.manager.upgrade() else {
            return;
        };
        let mut st = inner.lock();
        let State { watches, index, .. } = &mut *st;
        if let Some(s) = index
            .get(&self.id)
            .and_then(|key| watches.get_mut(key))
            .and_then(|w| w.subscribers.get_mut(&self.id))
        {
            s.shared = true;
        }
    }

    fn resolve(&self, ev: WatchEvent) -> Option<SharedEvent> {
        // `live`: an `Apply`, whose pending mark is cleared under the same lock
        // that reads the store, so no later version goes unannounced.
        let object = |v: Value, live: bool| -> Option<Arc<PackedObject>> {
            let id = stub_identity(&v).or_else(|| identity(&v));
            let stored = id.and_then(|id| {
                let inner = self.manager.upgrade()?;
                let mut st = inner.lock();
                let State { watches, index, .. } = &mut *st;
                let watch = watches.get_mut(index.get(&self.id)?)?;
                if live && let Some(s) = watch.subscribers.get_mut(&self.id) {
                    s.queued.remove(&id);
                }
                watch.store.get(&id).cloned()
            });
            stored.or_else(|| PackedObject::new(&v).map(Arc::new))
        };
        Some(match ev {
            WatchEvent::Init => SharedEvent::Init,
            WatchEvent::InitApply(o) => SharedEvent::InitApply(object(o, false)?),
            WatchEvent::InitDone => SharedEvent::InitDone,
            WatchEvent::Apply(o) => SharedEvent::Apply(object(o, true)?),
            WatchEvent::Delete(o) => SharedEvent::Delete(o),
            WatchEvent::Status(c) => SharedEvent::Status(c),
        })
    }
}

impl Drop for SharedSubscription {
    fn drop(&mut self) {
        if let Some(inner) = self.manager.upgrade() {
            unsubscribe(&inner, self.id);
        }
    }
}

fn unsubscribe(inner: &Arc<Inner>, id: SubId) {
    let mut st = inner.lock();
    let Some(key) = st.index.remove(&id) else {
        return;
    };
    let grace = inner.cfg.grace_period;
    let Some(watch) = st.watches.get_mut(&key) else {
        return;
    };
    watch.subscribers.remove(&id);
    if watch.subscribers.is_empty() {
        schedule_idle_stop(inner, watch, key, grace);
    }
}

fn schedule_idle_stop(inner: &Arc<Inner>, watch: &mut Watch, key: WatchKey, grace: Duration) {
    if let Some(t) = watch.idle.take() {
        t.abort();
    }
    watch.generation += 1;
    let generation = watch.generation;
    let weak = Arc::downgrade(inner);
    watch.idle = Some(tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        let Some(inner) = weak.upgrade() else { return };
        let mut st = inner.lock();
        let expired = st
            .watches
            .get(&key)
            .is_some_and(|w| w.generation == generation && w.subscribers.is_empty());
        if expired && let Some(mut w) = st.watches.remove(&key) {
            // This task is `w.idle`; only abort the pump.
            if let Some(p) = w.pump.take() {
                p.abort();
            }
        }
    }));
}

/// Internal, kube-type-free event.
enum Ev {
    Init,
    InitApply(Value),
    InitDone,
    Apply(Value),
    Delete(Value),
}

type EvStream = BoxStream<'static, Result<Ev, watcher::Error>>;

fn event_stream(client: &Client, key: &WatchKey, streaming: bool) -> EvStream {
    let ar = api_resource(&key.gvr);
    let mut wc = watcher::Config::default();
    if streaming {
        wc = wc.streaming_lists();
    }
    if let Some(selector) = &key.selector {
        wc = wc.labels(selector);
    }
    let api_version = key.gvr.api_version();
    let fix = move |mut v: Value| {
        // List items come without `apiVersion`; add it so consumers can rely on it.
        fill_type_meta(&mut v, &api_version, "");
        v
    };
    macro_rules! build {
        ($ty:ty, $value:expr) => {{
            let api: Api<$ty> = match &key.scope {
                ScopeKey::All => Api::all_with(client.clone(), &ar),
                ScopeKey::Namespace(ns) => Api::namespaced_with(client.clone(), ns, &ar),
            };
            watcher(api, wc)
                .default_backoff()
                .map(move |r| {
                    r.map(|ev| match ev {
                        watcher::Event::Init => Ev::Init,
                        watcher::Event::InitApply(o) => Ev::InitApply(fix($value(o))),
                        watcher::Event::InitDone => Ev::InitDone,
                        watcher::Event::Apply(o) => Ev::Apply(fix($value(o))),
                        watcher::Event::Delete(o) => Ev::Delete(fix($value(o))),
                    })
                })
                .boxed()
        }};
    }
    if key.metadata {
        build!(PartialObjectMeta<DynamicObject>, |o| to_value(&o))
    } else {
        build!(DynamicObject, into_value)
    }
}

/// What serialising `obj` yields, but moving its (large) body instead of
/// building a second copy of it.
fn into_value(obj: DynamicObject) -> Value {
    let Value::Object(mut map) = obj.data else {
        return to_value(&obj);
    };
    if let Some(types) = obj.types {
        map.insert("apiVersion".into(), Value::String(types.api_version));
        map.insert("kind".into(), Value::String(types.kind));
    }
    map.insert("metadata".into(), to_value(&obj.metadata));
    Value::Object(map)
}

#[allow(clippy::match_same_arms)]
pub(crate) fn is_forbidden(e: &watcher::Error) -> bool {
    let code = match e {
        watcher::Error::InitialListFailed(kube::Error::Api(s))
        | watcher::Error::WatchStartFailed(kube::Error::Api(s))
        | watcher::Error::WatchFailed(kube::Error::Api(s)) => s.code,
        watcher::Error::WatchError(s) => s.code, // same value, different box type
        _ => return false,
    };
    code == 403
}

async fn pump(weak: Weak<Inner>, mut stream: EvStream, key: WatchKey) {
    // Set after an error: how long silence has to last to mean "watching again".
    let mut quiet = None;
    loop {
        let item = match quiet {
            Some(wait) => {
                if let Ok(item) = tokio::time::timeout(wait, stream.next()).await {
                    item
                } else {
                    quiet = None;
                    let Some(inner) = weak.upgrade() else { return };
                    on_recovered(&inner, &key);
                    continue;
                }
            }
            None => stream.next().await,
        };
        let Some(item) = item else { return };
        let Some(inner) = weak.upgrade() else { return };
        quiet = None;
        let keep_going = match item {
            Ok(ev) => on_event(&inner, &key, ev),
            Err(e) if is_forbidden(&e) => {
                tracing::warn!(gvr = %key.gvr, error = %e, "forbidden");
                on_forbidden(&inner, &key, &e.to_string());
                false
            }
            Err(e) => {
                tracing::warn!(gvr = %key.gvr, error = %e, "watch error");
                let attempt = on_error(&inner, &key);
                quiet = attempt.map(|n| retry_delay(n) + inner.cfg.recovery_quiet);
                attempt.is_some()
            }
        };
        if !keep_going {
            return;
        }
    }
}

/// The longest the watcher's backoff (with its jitter) waits before retry `attempt`.
fn retry_delay(attempt: u32) -> Duration {
    let doubled = Duration::from_millis(800) * 2u32.pow(attempt.saturating_sub(1).min(6));
    doubled.min(Duration::from_secs(30)) * 2
}

/// The attempt number, or `None` when the watch is gone.
fn on_error(inner: &Arc<Inner>, key: &WatchKey) -> Option<u32> {
    let mut st = inner.lock();
    let w = st.watches.get_mut(key)?;
    w.failures += 1;
    let attempt = w.failures;
    w.set_conn(ConnState::Reconnecting { attempt });
    Some(attempt)
}

/// No error since the retry was due. A watch that never listed stays as it is.
fn on_recovered(inner: &Arc<Inner>, key: &WatchKey) {
    let mut st = inner.lock();
    if let Some(w) = st.watches.get_mut(key).filter(|w| w.synced) {
        w.failures = 0;
        w.set_conn(ConnState::Live);
    }
}

/// Apply a watcher event to the store and fan it out. Returns `false` when the
/// watch no longer exists (the pump should stop).
fn on_event(inner: &Arc<Inner>, key: &WatchKey, ev: Ev) -> bool {
    let mut st = inner.lock();
    let Some(w) = st.watches.get_mut(key) else {
        return false;
    };
    match ev {
        Ev::Init => w.pending = Some(HashMap::new()),
        Ev::InitApply(obj) => {
            if let Some(obj) = PackedObject::new(&obj) {
                w.pending
                    .get_or_insert_with(HashMap::new)
                    .insert(id_of(&obj), Arc::new(obj));
            }
        }
        Ev::InitDone => {
            w.store = w.pending.take().unwrap_or_default();
            w.synced = true;
            w.failures = 0;
            w.set_conn(ConnState::Live);
            w.broadcast(&WatchEvent::Init, |_| true);
            let objs: Vec<Arc<PackedObject>> = w.store.values().cloned().collect();
            for o in objs {
                w.broadcast_listed(&o);
            }
            w.broadcast(&WatchEvent::InitDone, |_| true);
            tracing::debug!(
                target: "profile",
                gvr = %key.gvr,
                rows = w.store.len(),
                at_us = jiff::Timestamp::now().as_microsecond(),
                "watch synced"
            );
        }
        Ev::Apply(obj) => {
            w.failures = 0;
            w.set_conn(ConnState::Live);
            if let Some(obj) = PackedObject::new(&obj).map(Arc::new) {
                w.store.insert(id_of(&obj), Arc::clone(&obj));
                w.broadcast_apply(&obj);
            }
        }
        Ev::Delete(obj) => {
            if let Some(id) = identity(&obj) {
                w.store.remove(&id);
                w.forget_queued(&id);
            }
            let ns = namespace_of(&obj);
            w.broadcast(&WatchEvent::Delete(obj.clone()), |s| s.wants(ns));
        }
    }
    if w.subscribers.is_empty() && w.idle.is_none() {
        // All subscribers vanished without unsubscribing (closed channels).
        let grace = inner.cfg.grace_period;
        schedule_idle_stop(inner, w, key.clone(), grace);
    }
    true
}

/// A `403` ended a watch. A cluster-wide watch hands its namespaced subscribers
/// to per-namespace watches; everyone else is told the watch failed.
fn on_forbidden(inner: &Arc<Inner>, key: &WatchKey, message: &str) {
    let mut st = inner.lock();
    let Some(mut w) = st.watches.remove(key) else {
        return;
    };
    // The current task is `w.pump`; just forget it. Abort only the idle timer.
    w.pump = None;
    w.abort_tasks();
    let failed = ConnState::Forbidden(message.to_owned());
    if key.scope == ScopeKey::All {
        st.forbidden.insert(key.gvr.clone());
    }
    for (id, sub) in w.subscribers {
        st.index.remove(&id);
        match (&key.scope, sub.ns.clone()) {
            (ScopeKey::All, Some(ns)) => {
                let nk = WatchKey {
                    gvr: key.gvr.clone(),
                    scope: ScopeKey::Namespace(ns),
                    metadata: key.metadata,
                    selector: key.selector.clone(),
                };
                let moved = Subscriber {
                    tx: sub.tx,
                    ns: None,
                    shared: sub.shared,
                    queued: sub.queued,
                };
                attach(inner, &mut st, nk, id, moved);
            }
            _ => {
                sub.send(WatchEvent::Status(failed.clone()));
            }
        }
    }
}

// Keep `Gvr`-keyed helpers visible to the discovery module.
impl ReflectorManager {
    /// Try cluster-wide watches again for kinds that answered `403` before.
    pub fn forget_forbidden(&self) {
        self.inner.lock().forbidden.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn into_value_matches_serialisation() {
        for doc in [
            json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "a", "namespace": "n"},
                   "spec": {"containers": []}, "status": {"phase": "Running"}}),
            json!({"metadata": {"name": "b"}}),
        ] {
            let obj: DynamicObject = serde_json::from_value(doc).unwrap();
            assert_eq!(into_value(obj.clone()), to_value(&obj));
        }
    }

    #[test]
    fn stubs_carry_only_the_identity() {
        let obj = json!({"metadata": {"name": "a", "namespace": "n"}, "spec": {}});
        let packed = PackedObject::new(&obj).unwrap();
        assert_eq!(
            stub_identity(&stub(&packed)),
            Some((Some("n".into()), "a".into()))
        );
        assert_eq!(stub_identity(&obj), None);
    }
}
