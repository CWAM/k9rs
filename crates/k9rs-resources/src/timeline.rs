//! Timeline: the state changes of each object that the watches saw during the
//! session, newest first. It lives in memory only and is bounded:
//! [`MAX_PER_OBJECT`] entries per object and [`MAX_OBJECTS`] objects, the
//! least recently changed one dropped first.
//!
//! [`transitions`] is pure: it compares two [`Snapshot`]s, the few fields of
//! an object the timeline looks at, decoded from the watch's packed JSON
//! without building the whole value. [`Timeline`] is the store; the caller
//! owns the lock, and computes a [`Change`] before taking it.
//!
//! Several views may watch the same object: an entry remembers the
//! `(uid, resourceVersion)` it came from, and a change already recorded is not
//! recorded again.

// Idea from sofka (https://github.com/nklmilojevic/sofka, src/timeline.rs @ 91ad233),
// MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

use std::collections::{BTreeMap, HashMap, VecDeque};

use k9rs_core::{Gvr, ObjectKey, PackedObject, Timestamp};
use serde::Deserialize;
use serde_json::Value;

use crate::why::Level;

/// Entries kept per object.
pub const MAX_PER_OBJECT: usize = 50;
/// Objects kept; the least recently changed is dropped first.
pub const MAX_OBJECTS: usize = 2000;

/// Waiting reasons of a container on its way up: not news.
const STARTING: &[&str] = &["ContainerCreating", "PodInitializing"];

/// Which object an entry is about: the version of its resource does not
/// matter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimelineKey {
    /// API group (`""` for the core group).
    pub group: String,
    /// Resource, plural.
    pub resource: String,
    /// Namespace, `None` for cluster-scoped objects.
    pub namespace: Option<String>,
    /// Name.
    pub name: String,
}

impl TimelineKey {
    /// The key of `name` in `namespace`, of `gvr`.
    pub fn new(gvr: &Gvr, namespace: Option<&str>, name: &str) -> Self {
        Self {
            group: gvr.group.clone(),
            resource: gvr.resource.clone(),
            namespace: namespace.map(str::to_owned),
            name: name.to_owned(),
        }
    }

    /// The key of an object.
    pub fn of(key: &ObjectKey) -> Self {
        Self::new(&key.gvr, key.namespace.as_deref(), &key.name)
    }
}

/// One state change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// When the watch saw it.
    pub at: Timestamp,
    /// How it reads.
    pub level: Level,
    /// What changed, one line, as the cluster wrote it (not escaped).
    pub text: String,
}

/// An entry and the object version it came from.
#[derive(Debug, Clone)]
struct Recorded {
    entry: Entry,
    uid: String,
    version: String,
}

#[derive(Debug, Default)]
struct History {
    /// Oldest first.
    entries: VecDeque<Recorded>,
    /// Its place in [`Timeline::order`].
    touched: u64,
}

/// What one watch event adds to the timeline. Built without the store's lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    key: TimelineKey,
    uid: String,
    version: String,
    /// When the object was created, if this is the first the watches saw
    /// of it: it is news only if that is after recording started.
    created: Option<Timestamp>,
    entries: Vec<(Level, String)>,
}

/// The state changes of objects, see the [module](self).
#[derive(Debug)]
pub struct Timeline {
    started: Timestamp,
    objects: HashMap<TimelineKey, History>,
    /// Objects by when they last changed, for dropping the oldest.
    order: BTreeMap<u64, TimelineKey>,
    seq: u64,
    /// Bumped at every change, for views that redraw on news.
    version: u64,
}

impl Timeline {
    /// An empty timeline that records from `started`.
    pub fn new(started: Timestamp) -> Self {
        Self {
            started,
            objects: HashMap::new(),
            order: BTreeMap::new(),
            seq: 0,
            version: 0,
        }
    }

    /// When recording started.
    pub fn started(&self) -> Timestamp {
        self.started
    }

    /// Changes so far: it grows with every recorded or dropped entry.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Objects with a history.
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    /// No object has a history.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Forget everything and record from `started` (a context switch).
    pub fn clear(&mut self, started: Timestamp) {
        self.started = started;
        self.objects.clear();
        self.order.clear();
        self.version += 1;
    }

    /// The entries of `key`, newest first.
    pub fn entries(&self, key: &TimelineKey) -> Vec<Entry> {
        self.objects.get(key).map_or_else(Vec::new, |h| {
            h.entries.iter().rev().map(|r| r.entry.clone()).collect()
        })
    }

    /// Record `change`, seen at `now`; `false` if it adds nothing (another
    /// view recorded it already, or it is not news).
    pub fn record(&mut self, change: Change, now: Timestamp) -> bool {
        let Change {
            key,
            uid,
            version,
            created,
            mut entries,
        } = change;
        if let Some(at) = created
            && at >= self.started
        {
            entries.insert(0, (Level::Info, "created".to_owned()));
        }
        if entries.is_empty() {
            return false;
        }
        if let Some(h) = self.objects.get(&key)
            && h.entries
                .iter()
                .any(|r| r.uid == uid && r.version == version)
        {
            return false;
        }
        self.seq += 1;
        let seq = self.seq;
        let history = self.objects.entry(key.clone()).or_default();
        if history.touched != 0 {
            self.order.remove(&history.touched);
        }
        history.touched = seq;
        self.order.insert(seq, key);
        for (level, text) in entries {
            let entry = Entry {
                at: now,
                level,
                text,
            };
            history.entries.push_back(Recorded {
                entry,
                uid: uid.clone(),
                version: version.clone(),
            });
        }
        while history.entries.len() > MAX_PER_OBJECT {
            history.entries.pop_front();
        }
        while self.objects.len() > MAX_OBJECTS {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            self.objects.remove(&oldest);
        }
        self.version += 1;
        true
    }
}

// --------------------------------------------------------------- snapshots

/// The fields of an object the timeline compares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    metadata: Meta,
    spec: Spec,
    status: Status,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Meta {
    uid: Option<String>,
    resource_version: Option<String>,
    generation: Option<i64>,
    creation_timestamp: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Spec {
    replicas: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Status {
    phase: Option<String>,
    conditions: Option<Vec<Condition>>,
    container_statuses: Option<Vec<ContainerStatus>>,
    init_container_statuses: Option<Vec<ContainerStatus>>,
    ready_replicas: Option<i64>,
    /// Daemon sets.
    number_ready: Option<i64>,
    desired_number_scheduled: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Condition {
    #[serde(rename = "type")]
    kind: Option<String>,
    status: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ContainerStatus {
    name: Option<String>,
    restart_count: Option<i64>,
    state: Option<State>,
    last_state: Option<State>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct State {
    waiting: Option<Reason>,
    terminated: Option<Reason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Reason {
    reason: Option<String>,
}

fn text(s: Option<&String>) -> &str {
    s.map_or("", String::as_str)
}

impl Snapshot {
    /// Decode the fields the timeline needs from compact JSON; `None` if it
    /// is not an object.
    pub fn from_json(json: &[u8]) -> Option<Self> {
        serde_json::from_slice(json).ok()
    }

    /// [`Self::from_json`] of a parsed object.
    pub fn from_value(obj: &Value) -> Option<Self> {
        Self::deserialize(obj).ok()
    }

    fn uid(&self) -> &str {
        text(self.metadata.uid.as_ref())
    }

    fn resource_version(&self) -> &str {
        text(self.metadata.resource_version.as_ref())
    }

    fn condition(&self, kind: &str) -> Option<&Condition> {
        self.status
            .conditions
            .iter()
            .flatten()
            .find(|c| text(c.kind.as_ref()) == kind)
    }

    fn containers(&self) -> impl Iterator<Item = (&str, &ContainerStatus)> {
        let inits = self.status.init_container_statuses.iter().flatten();
        let main = self.status.container_statuses.iter().flatten();
        inits.map(|c| ("init ", c)).chain(main.map(|c| ("", c)))
    }

    fn ready_replicas(&self) -> Option<i64> {
        self.status.ready_replicas.or(self.status.number_ready)
    }

    fn desired(&self) -> Option<i64> {
        self.status.desired_number_scheduled.or(self.spec.replicas)
    }
}

/// The level of a pod phase.
fn phase_level(phase: &str) -> Level {
    match phase {
        "Running" | "Succeeded" => Level::Good,
        "Failed" => Level::Critical,
        _ => Level::Warn,
    }
}

/// `reason` if there is one, as ` (reason)`.
fn because(reason: Option<&String>) -> String {
    match text(reason) {
        "" => String::new(),
        r => format!(" ({r})"),
    }
}

/// What changed between two versions of an object of `gvr`, in the order
/// the timeline shows them. Nothing if only bookkeeping (resourceVersion,
/// managed fields) changed, and no restarts when the object was recreated
/// (its uid changed).
pub fn transitions(gvr: &Gvr, prev: &Snapshot, new: &Snapshot) -> Vec<(Level, String)> {
    let mut out = Vec::new();
    let same = prev.uid() == new.uid();
    if !same {
        out.push((Level::Info, "recreated".to_owned()));
    }
    if same
        && let (Some(a), Some(b)) = (prev.metadata.generation, new.metadata.generation)
        && b > a
    {
        out.push((Level::Info, format!("spec changed (generation {b})")));
    }
    if gvr.group.is_empty() && gvr.resource == "pods" {
        pod(prev, new, same, &mut out);
    }
    let workload = gvr.group == "apps"
        && matches!(
            gvr.resource.as_str(),
            "deployments" | "statefulsets" | "daemonsets" | "replicasets"
        );
    if workload {
        replicas(prev, new, &mut out);
        for kind in ["Available", "Progressing"] {
            flip(prev, new, kind, &mut out);
        }
    }
    flip(prev, new, "Ready", &mut out);
    out
}

fn pod(prev: &Snapshot, new: &Snapshot, same: bool, out: &mut Vec<(Level, String)>) {
    let (a, b) = (
        text(prev.status.phase.as_ref()),
        text(new.status.phase.as_ref()),
    );
    if a != b && !b.is_empty() {
        let from = if a.is_empty() {
            String::new()
        } else {
            format!("{a} → ")
        };
        out.push((phase_level(b), format!("phase {from}{b}")));
    }
    for (prefix, c) in new.containers() {
        let name = text(c.name.as_ref());
        let old = prev
            .containers()
            .find(|(p, o)| *p == prefix && text(o.name.as_ref()) == name)
            .map(|(_, o)| o);
        let restarts = c.restart_count.unwrap_or(0);
        let before = old.and_then(|o| o.restart_count).unwrap_or(0);
        if same && restarts > before {
            let last = c.last_state.as_ref().and_then(|s| s.terminated.as_ref());
            let reason = because(last.and_then(|t| t.reason.as_ref()));
            let text = format!("{prefix}container {name} restarted{reason}, {restarts} restarts");
            out.push((Level::Warn, text));
        }
        let waiting = |c: Option<&ContainerStatus>| {
            let w = c
                .and_then(|c| c.state.as_ref())
                .and_then(|s| s.waiting.as_ref());
            text(w.and_then(|w| w.reason.as_ref())).to_owned()
        };
        let (was, is) = (waiting(old), waiting(Some(c)));
        if is != was && !is.is_empty() && !STARTING.contains(&is.as_str()) {
            let level = if is.ends_with("BackOff") || is.starts_with("Err") || is.contains("Error")
            {
                Level::Critical
            } else {
                Level::Warn
            };
            out.push((level, format!("{prefix}container {name} waiting: {is}")));
        }
    }
}

fn replicas(prev: &Snapshot, new: &Snapshot, out: &mut Vec<(Level, String)>) {
    let (a, b) = (
        prev.ready_replicas().unwrap_or(0),
        new.ready_replicas().unwrap_or(0),
    );
    if a == b {
        return;
    }
    let desired = new.desired();
    let level = match desired {
        Some(d) if b >= d => Level::Good,
        _ if b == 0 => Level::Critical,
        _ => Level::Warn,
    };
    let of = desired.map(|d| format!(" of {d}")).unwrap_or_default();
    out.push((level, format!("ready replicas {a} → {b}{of}")));
}

/// A condition whose status changed; one that appears is a change from
/// nothing, one that goes away is not reported.
fn flip(prev: &Snapshot, new: &Snapshot, kind: &str, out: &mut Vec<(Level, String)>) {
    let Some(c) = new.condition(kind) else { return };
    let is = text(c.status.as_ref());
    let was = prev.condition(kind).map_or("", |c| text(c.status.as_ref()));
    if is == was {
        return;
    }
    let reason = because(c.reason.as_ref());
    let (level, text) = match (kind, is) {
        (_, "True") => (Level::Good, format!("{kind}{reason}")),
        ("Progressing" | "Available", "False") => (Level::Critical, format!("not {kind}{reason}")),
        (_, "False") => (Level::Warn, format!("not {kind}{reason}")),
        _ => (Level::Warn, format!("{kind} is {is}{reason}")),
    };
    out.push((level, text));
}

/// What a watch's update of an object of `gvr` adds, `prev` being the
/// version the view had (`None`: the first it sees). `None` when there is
/// nothing to add: the same version again, or only bookkeeping changed.
pub fn change(gvr: &Gvr, prev: Option<&PackedObject>, new: &PackedObject) -> Option<Change> {
    if prev.is_some_and(|p| p.json() == new.json()) {
        return None;
    }
    let now = Snapshot::from_json(new.json())?;
    let (created, entries) = match prev {
        // Filtered out until now, or created since the list.
        None => {
            let created = now
                .metadata
                .creation_timestamp
                .as_deref()
                .and_then(|t| t.parse().ok());
            (created, Vec::new())
        }
        Some(p) => {
            let before = Snapshot::from_json(p.json())?;
            if before.resource_version() == now.resource_version() && before.uid() == now.uid() {
                return None;
            }
            (None, transitions(gvr, &before, &now))
        }
    };
    if created.is_none() && entries.is_empty() {
        return None;
    }
    Some(Change {
        key: TimelineKey::new(gvr, new.namespace(), new.name()),
        uid: now.uid().to_owned(),
        version: now.resource_version().to_owned(),
        created,
        entries,
    })
}

/// A deletion of `obj`, an object of `gvr`, in its last known state.
pub fn deletion(gvr: &Gvr, obj: &Value) -> Option<Change> {
    let (namespace, name) = k9rs_core::json::identity(obj)?;
    let snapshot = Snapshot::from_value(obj).unwrap_or_default();
    Some(Change {
        key: TimelineKey::new(gvr, namespace.as_deref(), &name),
        uid: snapshot.uid().to_owned(),
        // Its last version may be the one an update was recorded from.
        version: format!("{}-deleted", snapshot.resource_version()),
        created: None,
        entries: vec![(Level::Warn, "deleted".to_owned())],
    })
}

#[cfg(test)]
mod tests;
