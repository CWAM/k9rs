//! `shift-d` in a YAML view: the diff against last-applied, kept current by a
//! watch of the one object it shows.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use k9rs_core::{Action, Gvr, WatchEvent};
use k9rs_tui::{DetailFeed, DetailUpdate};
use kube::Client;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::diff_view::{self, Gutter};
use crate::live::TaskGuard;

struct State {
    obj: Value,
    /// Show the field-owner gutter (`m`).
    owners: bool,
    deleted: bool,
}

struct Target {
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
        let (mut text, mut gutter) =
            diff_view::last_applied(&state.obj, &self.api_version, &self.kind, state.owners)?;
        if state.deleted {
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
        actions: UnboundedSender<Action>,
    ) -> Option<(Self, String, Gutter)> {
        let meta = |k: &str| obj.pointer(k).and_then(Value::as_str).map(str::to_owned);
        let name = meta("/metadata/name")?;
        let namespace = meta("/metadata/namespace");
        let target = Arc::new(Target {
            api_version: gvr.api_version(),
            kind,
            state: Mutex::new(State {
                obj,
                owners: true,
                deleted: false,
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
        self.target.lock().obj.clone()
    }

    /// `m`: hide or show the field owners.
    pub fn toggle_owners(&self) {
        let mut state = self.target.lock();
        state.owners = !state.owners;
        self.target.publish(&state);
    }
}

async fn follow(mut watch: k9rs_kube::Subscription, target: Arc<Target>) {
    // Whether the current list has the object.
    let mut listed = false;
    while let Some(event) = watch.rx.recv().await {
        let mut state = target.lock();
        match event {
            WatchEvent::Init => listed = false,
            WatchEvent::InitApply(obj) | WatchEvent::Apply(obj) => {
                listed = true;
                if obj == state.obj && !state.deleted {
                    continue;
                }
                state.obj = obj;
                state.deleted = false;
            }
            WatchEvent::InitDone if !listed => state.deleted = true,
            WatchEvent::Delete(_) => state.deleted = true,
            WatchEvent::InitDone | WatchEvent::Status(_) => continue,
        }
        target.publish(&state);
    }
}
