//! Diff views kept current by watches of the objects they show: `shift-d` in a
//! YAML view (against last-applied) and `:diff` (two objects).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use k9rs_core::{Action, ConnState, Gvr, WatchEvent};
use k9rs_resources::diff;
use k9rs_resources::sanitize;
use k9rs_tui::{DetailFeed, DetailUpdate};
use kube::Client;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::diff_view::{self, Gutter};
use crate::live::TaskGuard;

/// An object as a watch of it last saw it.
struct Seen {
    obj: Value,
    deleted: bool,
    /// Whether the current list has the object.
    listed: bool,
}

impl Seen {
    fn new(obj: Value) -> Self {
        Self {
            obj,
            deleted: false,
            listed: false,
        }
    }

    /// Take in a watch event; `true` if the object or its existence changed.
    fn apply(&mut self, event: WatchEvent) -> bool {
        match event {
            WatchEvent::Init => self.listed = false,
            WatchEvent::InitApply(obj) | WatchEvent::Apply(obj) => {
                self.listed = true;
                if obj != self.obj || self.deleted {
                    self.obj = obj;
                    self.deleted = false;
                    return true;
                }
            }
            WatchEvent::InitDone if !self.listed => {
                return !std::mem::replace(&mut self.deleted, true);
            }
            WatchEvent::Delete(_) => return !std::mem::replace(&mut self.deleted, true),
            WatchEvent::InitDone | WatchEvent::Status(_) => {}
        }
        false
    }
}

struct State {
    seen: Seen,
    /// Show the field-owner gutter (`m`).
    owners: bool,
}

struct Target {
    gvr: Gvr,
    /// Show Secret values: the view was decoded (`x`).
    reveal: bool,
    api_version: String,
    kind: String,
    state: Mutex<State>,
    feed: DetailFeed,
    actions: UnboundedSender<Action>,
}

impl Target {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn render(&self, state: &State) -> Option<(String, Gutter)> {
        let mut shown = state.seen.obj.clone();
        if !self.reveal {
            sanitize::redact_secret_keeping_last_applied(&mut shown, &self.gvr);
        }
        let (mut text, mut gutter) =
            diff_view::last_applied(&shown, &self.api_version, &self.kind, state.owners)?;
        if !self.reveal && sanitize::is_secret(&shown, &self.gvr) {
            text.insert_str(
                0,
                "# Secret values are redacted; x, then shift-d, compares them\n",
            );
            if !gutter.is_empty() {
                gutter.insert(0, ('-', String::new()));
            }
        }
        if state.seen.deleted {
            text.insert_str(0, "# deleted; this is its last state\n");
            if !gutter.is_empty() {
                gutter.insert(0, ('-', String::new()));
            }
        }
        Some((text, gutter))
    }

    /// Show `state`, or say that there is nothing left to compare.
    fn publish(&self, state: &State) {
        let (text, gutter) = self.render(state).unwrap_or_else(|| {
            let gone = "the last-applied-configuration annotation was removed\n";
            (gone.to_owned(), Vec::new())
        });
        self.feed.publish(DetailUpdate {
            title: None,
            text,
            gutter,
        });
        let _ = self.actions.send(Action::Render);
    }
}

/// A live last-applied diff. Dropping it stops the watch.
pub struct LiveDiff {
    target: Arc<Target>,
    _watch: TaskGuard,
}

impl LiveDiff {
    /// Start watching `obj`, a `gvr` object of `kind`. Returns the diff as it
    /// is now with it, or `None` if there is nothing to show.
    pub fn open(
        client: Client,
        gvr: &Gvr,
        kind: String,
        obj: Value,
        reveal: bool,
        actions: UnboundedSender<Action>,
    ) -> Option<(Self, String, Gutter)> {
        let meta = |k: &str| obj.pointer(k).and_then(Value::as_str).map(str::to_owned);
        let name = meta("/metadata/name")?;
        let namespace = meta("/metadata/namespace");
        let target = Arc::new(Target {
            gvr: gvr.clone(),
            reveal,
            api_version: gvr.api_version(),
            kind,
            state: Mutex::new(State {
                seen: Seen::new(obj),
                owners: true,
            }),
            feed: DetailFeed::default(),
            actions,
        });
        let (text, gutter) = target.render(&target.lock())?;
        let watch = k9rs_kube::watch_object(client, gvr, namespace.as_deref(), &name);
        let task = tokio::spawn(follow(watch, Arc::clone(&target)));
        let diff = Self {
            target,
            _watch: TaskGuard(task),
        };
        Some((diff, text, gutter))
    }

    /// Where the view gets later content from.
    pub fn feed(&self) -> DetailFeed {
        self.target.feed.clone()
    }

    /// The object as last seen.
    pub fn object(&self) -> Value {
        self.target.lock().seen.obj.clone()
    }

    /// `m`: hide or show the field owners.
    pub fn toggle_owners(&self) {
        let mut state = self.target.lock();
        state.owners = !state.owners;
        self.target.publish(&state);
    }
}

async fn follow(mut watch: k9rs_kube::Subscription, target: Arc<Target>) {
    while let Some(event) = watch.rx.recv().await {
        let mut state = target.lock();
        if state.seen.apply(event) {
            target.publish(&state);
        }
    }
}

/// One object of a two-sided diff.
pub struct PairSide {
    /// The cluster it is on.
    pub client: Client,
    /// Its kind there.
    pub gvr: Gvr,
    /// Its namespace.
    pub namespace: Option<String>,
    /// How the view names the side.
    pub label: String,
    /// The object as first read.
    pub obj: Value,
}

/// What the header says of a side.
struct SideState {
    label: String,
    seen: Seen,
    api_version: String,
    kind: String,
    /// The server no longer lets us watch.
    frozen: bool,
}

impl SideState {
    fn label(&self) -> String {
        let mut label = self.label.clone();
        if self.seen.deleted {
            label.push_str(" (deleted; this is its last state)");
        } else if self.frozen {
            label.push_str(" (not live: cannot watch)");
        }
        label
    }

    fn apply(&mut self, event: WatchEvent) -> bool {
        match event {
            WatchEvent::Status(ConnState::Forbidden(_) | ConnState::Failed(_)) => {
                !std::mem::replace(&mut self.frozen, true)
            }
            WatchEvent::InitApply(mut obj) => {
                diff_view::fill_type_meta(&mut obj, &self.api_version, &self.kind);
                self.seen.apply(WatchEvent::InitApply(obj))
            }
            WatchEvent::Apply(mut obj) => {
                diff_view::fill_type_meta(&mut obj, &self.api_version, &self.kind);
                self.seen.apply(WatchEvent::Apply(obj))
            }
            other => self.seen.apply(other),
        }
    }
}

fn across(a: &SideState, b: &SideState) -> (String, Gutter) {
    let d = diff::diff_objects_across(&a.label(), &a.seen.obj, &b.label(), &b.seen.obj);
    diff_view::across(&d)
}

/// Compare two objects of the same `kind`, and publish the comparison to the
/// returned feed whenever either changes, for as long as the future is polled.
/// Returns the comparison of the objects as they are now with it.
pub fn live_pair(
    [a, b]: [PairSide; 2],
    kind: &str,
    actions: UnboundedSender<Action>,
) -> (String, Gutter, DetailFeed, impl Future<Output = ()> + use<>) {
    let open = |side: PairSide| {
        let name = side
            .obj
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let watch =
            k9rs_kube::watch_object(side.client, &side.gvr, side.namespace.as_deref(), &name);
        let api_version = side.gvr.api_version();
        let mut obj = side.obj;
        diff_view::fill_type_meta(&mut obj, &api_version, kind);
        let state = SideState {
            label: side.label,
            seen: Seen::new(obj),
            api_version,
            kind: kind.to_owned(),
            frozen: false,
        };
        (watch, state)
    };
    let ((mut watch_a, mut a), (mut watch_b, mut b)) = (open(a), open(b));
    let (text, gutter) = across(&a, &b);
    let feed = DetailFeed::default();
    let out = feed.clone();
    let follow = async move {
        loop {
            let changed = tokio::select! {
                Some(event) = watch_a.rx.recv() => a.apply(event),
                Some(event) = watch_b.rx.recv() => b.apply(event),
                else => break,
            };
            if changed {
                let (text, gutter) = across(&a, &b);
                out.publish(DetailUpdate {
                    title: None,
                    text,
                    gutter,
                });
                let _ = actions.send(Action::Render);
            }
        }
    };
    (text, gutter, feed, follow)
}
