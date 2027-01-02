//! The why and timeline views of one object, and the session's
//! [`SharedTimeline`] that every table's watch task feeds.
//!
//! *Why* ([`SharedWhy`]) is filled by a task that gathers the evidence
//! (`k9rs_kube::fetch::why_related`) and diagnoses it
//! (`k9rs_resources::why`); `r` gathers it again. *Timeline*
//! ([`TimelineView`]) reads the shared timeline and redraws when it grows.

// Ideas from sofka (https://github.com/nklmilojevic/sofka, src/explain.rs,
// src/timeline.rs and src/app/timeline.rs @ 91ad233), MIT OR Apache-2.0,
// Copyright (c) 2026 Nikola Milojević.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use k9rs_core::{Action, Gvr, KeyCode, PackedObject};
use k9rs_kube::fetch;
use k9rs_resources::timeline::{self, Timeline, TimelineKey};
use k9rs_resources::why::{Finding, diagnose};
use k9rs_tui::chrome::hms;
use k9rs_tui::{Component, FindingsView, KeyHint};
use ratatui::Frame;
use ratatui::layout::Rect;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// The state changes the watches saw this session, shared by every view.
#[derive(Debug, Clone)]
pub struct SharedTimeline(Arc<Mutex<Timeline>>);

impl Default for SharedTimeline {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Timeline::new(Timestamp::now()))))
    }
}

impl SharedTimeline {
    /// Lock the timeline.
    pub fn lock(&self) -> MutexGuard<'_, Timeline> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A watch of `gvr` updated an object the view had as `prev`. What it
    /// adds is worked out before the lock is taken, and most updates add
    /// nothing.
    pub fn saw(&self, gvr: &Gvr, prev: Option<&PackedObject>, new: &PackedObject) {
        // Events change all the time and have no state of their own.
        if gvr.resource == "events" {
            return;
        }
        if let Some(change) = timeline::change(gvr, prev, new) {
            self.lock().record(change, Timestamp::now());
        }
    }

    /// A watch of `gvr` saw `obj` deleted.
    pub fn gone(&self, gvr: &Gvr, obj: &Value) {
        if gvr.resource == "events" {
            return;
        }
        if let Some(change) = timeline::deletion(gvr, obj) {
            self.lock().record(change, Timestamp::now());
        }
    }

    /// Forget everything: a new context.
    pub fn clear(&self) {
        self.lock().clear(Timestamp::now());
    }
}

// ----------------------------------------------------------------------- why

/// The why view as the shell draws it and its task fills it.
#[derive(Debug, Clone)]
pub struct SharedWhy {
    view: Arc<Mutex<FindingsView>>,
    /// Asks the task to gather the evidence again.
    again: UnboundedSender<()>,
}

impl SharedWhy {
    /// Wrap `view`; `again` reaches the task that fills it.
    pub fn new(view: FindingsView, again: UnboundedSender<()>) -> Self {
        Self {
            view: Arc::new(Mutex::new(view)),
            again,
        }
    }

    /// Lock the view.
    pub fn lock(&self) -> MutexGuard<'_, FindingsView> {
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Component for SharedWhy {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        if let Action::Key(k) = action
            && k.code == KeyCode::Char('r')
            && !k.ctrl
            && !k.alt
        {
            let _ = self.again.send(());
            return vec![Action::Status("gathering the evidence again…".into())];
        }
        self.lock().handle_action(action)
    }
    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        Component::draw(&mut *self.lock(), frame, area);
    }
    fn title(&self) -> String {
        self.lock().title()
    }
    fn hints(&self) -> Vec<KeyHint> {
        let mut hints = self.lock().hints();
        hints.push(KeyHint::new("r", "refresh"));
        hints
    }
}

/// What the why task needs.
pub struct WhyArgs {
    /// The API server.
    pub client: kube::Client,
    /// The object's resource.
    pub gvr: Gvr,
    /// Its kind, which its events name.
    pub kind: Option<String>,
    /// The object as the table had it.
    pub obj: Value,
    /// The view to fill.
    pub view: SharedWhy,
    /// `r` was pressed.
    pub again: UnboundedReceiver<()>,
    /// Where redraw requests go.
    pub tx: UnboundedSender<Action>,
}

/// Diagnose the object, and again at every `r`, until the view is closed.
pub async fn run(mut a: WhyArgs) {
    let (namespace, name) = k9rs_core::json::identity(&a.obj).unwrap_or_default();
    let mut obj = Some(a.obj);
    loop {
        if let Some(obj) = &mut obj {
            if let Some(kind) = &a.kind {
                k9rs_core::json::fill_type_meta(obj, "", kind);
            }
            let related = fetch::why_related(&a.client, &a.gvr, a.kind.as_deref(), obj).await;
            let found = diagnose(&a.gvr, obj, &related, Timestamp::now());
            a.view.lock().set(found);
        }
        let _ = a.tx.send(Action::Render);
        if a.again.recv().await.is_none() {
            return;
        }
        // The object may have changed since, or be gone.
        obj = match fetch::get_object(&a.client, &a.gvr, namespace.as_deref(), &name).await {
            Ok(o) => Some(o),
            Err(e) => {
                a.view.lock().fail(format!("cannot read {name}: {e}"));
                None
            }
        };
    }
}

// ------------------------------------------------------------------ timeline

/// One object's timeline, redrawn when the shared timeline grows.
#[derive(Debug)]
pub struct TimelineView {
    view: FindingsView,
    timeline: SharedTimeline,
    key: TimelineKey,
    /// The timeline's version last shown.
    shown: Option<u64>,
    tz: TimeZone,
}

impl TimelineView {
    /// The timeline of `key`, drawn by `view`.
    pub fn new(view: FindingsView, timeline: SharedTimeline, key: TimelineKey) -> Self {
        let tz = TimeZone::system();
        let since = hms(timeline.lock().started(), &tz);
        let empty = format!(
            "No changes of {} seen since {since}. The timeline records, in memory, the \
             state changes of the kinds a view was watching while it was open; a context \
             switch clears it.",
            key.name
        );
        let mut v = Self {
            view: view.with_empty(empty),
            timeline,
            key,
            shown: None,
            tz,
        };
        v.load();
        v
    }

    /// The lines shown: the entries, newest first.
    pub fn lines(&self) -> &[Finding] {
        self.view.lines()
    }

    /// Read the timeline again if it changed; `true` if it did.
    fn load(&mut self) -> bool {
        let (version, entries) = {
            let t = self.timeline.lock();
            if self.shown == Some(t.version()) {
                return false;
            }
            (t.version(), t.entries(&self.key))
        };
        self.shown = Some(version);
        let lines = entries
            .into_iter()
            .map(|e| Finding::new(0, e.level, format!("{}  {}", hms(e.at, &self.tz), e.text)))
            .collect();
        self.view.set(lines);
        true
    }
}

impl Component for TimelineView {
    fn handle_action(&mut self, action: &Action) -> Vec<Action> {
        if *action == Action::Tick {
            return if self.load() {
                vec![Action::Render]
            } else {
                Vec::new()
            };
        }
        self.view.handle_action(action)
    }
    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.view.draw(frame, area);
    }
    fn refresh(&mut self) {
        self.load();
    }
    fn title(&self) -> String {
        self.view.title()
    }
    fn hints(&self) -> Vec<KeyHint> {
        self.view.hints()
    }
}
