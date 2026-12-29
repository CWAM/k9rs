//! What is asked of the API server for a view is read by a task, so that keys
//! are handled meanwhile. The answer comes back to the controller loop, named
//! after the view it was asked from, and is dropped when that view is no
//! longer on top.

use std::collections::HashMap;
use std::future::Future;

use futures::future::BoxFuture;
use k9rs_tui::PaneId;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::AppController;
use crate::live::TaskGuard;
use crate::msg::ViewId;

/// What to do with an answer.
type Then = Box<dyn for<'a> FnOnce(&'a mut AppController) -> BoxFuture<'a, ()> + Send>;

/// Who an answer is for.
enum Route {
    /// The user asked from view `origin`; only their latest request counts.
    Latest {
        pane: PaneId,
        origin: Option<ViewId>,
        seq: u64,
    },
    /// A refresh of `view`.
    Refresh { pane: PaneId, view: ViewId },
    /// Whether `view` may still show what it shows.
    Recheck {
        pane: PaneId,
        view: ViewId,
        seq: u64,
    },
    /// About the connection, whatever view is on top.
    Session { slot: Slot, seq: u64 },
}

/// What is asked about the connection itself; the latest request of a slot
/// counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Slot {
    /// A context being connected to.
    Connect,
    /// Discovery being read again.
    Discovery,
    /// The client being built again with new credentials.
    Credentials,
}

/// An answer on its way back.
pub(super) struct Fetched {
    route: Route,
    then: Then,
}

/// The requests in flight.
pub(super) struct Fetches {
    tx: UnboundedSender<Fetched>,
    pub(super) rx: UnboundedReceiver<Fetched>,
    seq: u64,
    /// The user's latest request per pane.
    asked: HashMap<PaneId, (u64, TaskGuard)>,
    /// The views being refreshed.
    refreshing: HashMap<ViewId, TaskGuard>,
    /// The views whose permissions are being asked about.
    rechecking: HashMap<ViewId, (u64, TaskGuard)>,
    /// What is in flight about the connection.
    session: HashMap<Slot, (u64, TaskGuard)>,
}

impl Default for Fetches {
    fn default() -> Self {
        let (tx, rx) = unbounded_channel();
        Self {
            tx,
            rx,
            seq: 0,
            asked: HashMap::new(),
            refreshing: HashMap::new(),
            rechecking: HashMap::new(),
            session: HashMap::new(),
        }
    }
}

impl Fetches {
    fn spawn<T: Send + 'static>(
        &self,
        route: Route,
        get: impl Future<Output = T> + Send + 'static,
        then: impl for<'a> FnOnce(&'a mut AppController, T) -> BoxFuture<'a, ()> + Send + 'static,
    ) -> TaskGuard {
        let tx = self.tx.clone();
        TaskGuard(tokio::spawn(async move {
            let got = get.await;
            let then: Then = Box::new(move |c| then(c, got));
            let _ = tx.send(Fetched { route, then });
        }))
    }
}

impl AppController {
    /// Run `get` in the background, then `then` with what it got, unless the
    /// user has left the view on top now, or has asked for something else.
    pub(super) fn fetch<T: Send + 'static>(
        &mut self,
        get: impl Future<Output = T> + Send + 'static,
        then: impl for<'a> FnOnce(&'a mut Self, T) -> BoxFuture<'a, ()> + Send + 'static,
    ) {
        self.fetches.seq += 1;
        let (pane, seq) = (self.current_pane(), self.fetches.seq);
        let origin = self.top_id();
        let route = Route::Latest { pane, origin, seq };
        let task = self.fetches.spawn(route, get, then);
        // An earlier request of the pane is stopped.
        self.fetches.asked.insert(pane, (seq, task));
    }

    /// Like [`Self::fetch`], to bring the top view up to date. It does not
    /// count as something the user asked for, and one runs per view.
    pub(super) fn refresh<T: Send + 'static>(
        &mut self,
        get: impl Future<Output = T> + Send + 'static,
        then: impl for<'a> FnOnce(&'a mut Self, T) -> BoxFuture<'a, ()> + Send + 'static,
    ) {
        let pane = self.current_pane();
        let Some(view) = self.top_id() else { return };
        if self.fetches.refreshing.contains_key(&view) {
            return;
        }
        let task = self.fetches.spawn(Route::Refresh { pane, view }, get, then);
        self.fetches.refreshing.insert(view, task);
    }

    /// Ask whether the top view may still show what it shows. A later question
    /// about the same view replaces this one: its answers would be stale.
    pub(super) fn recheck<T: Send + 'static>(
        &mut self,
        get: impl Future<Output = T> + Send + 'static,
        then: impl for<'a> FnOnce(&'a mut Self, T) -> BoxFuture<'a, ()> + Send + 'static,
    ) {
        let pane = self.current_pane();
        let Some(view) = self.top_id() else { return };
        self.fetches.seq += 1;
        let seq = self.fetches.seq;
        let route = Route::Recheck { pane, view, seq };
        let task = self.fetches.spawn(route, get, then);
        self.fetches.rechecking.insert(view, (seq, task));
    }

    /// Run `get` about the connection in the background, then `then`, whatever
    /// the user looks at by then. An earlier request of `slot` is stopped.
    pub(super) fn fetch_session<T: Send + 'static>(
        &mut self,
        slot: Slot,
        get: impl Future<Output = T> + Send + 'static,
        then: impl for<'a> FnOnce(&'a mut Self, T) -> BoxFuture<'a, ()> + Send + 'static,
    ) {
        self.fetches.seq += 1;
        let seq = self.fetches.seq;
        let task = self.fetches.spawn(Route::Session { slot, seq }, get, then);
        self.fetches.session.insert(slot, (seq, task));
    }

    /// Stop what is in flight for `slot`.
    pub(super) fn cancel_session(&mut self, slot: Slot) {
        self.fetches.session.remove(&slot);
    }

    /// Is something of `slot` in flight?
    pub(super) fn session_busy(&self, slot: Slot) -> bool {
        self.fetches.session.contains_key(&slot)
    }

    /// Has the pane on top something the user asked for on its way?
    pub(super) fn opening(&self) -> bool {
        self.fetches.asked.contains_key(&self.current_pane())
    }

    /// Is anything the user asked for on its way, in any pane?
    pub(super) fn any_opening(&self) -> bool {
        !self.fetches.asked.is_empty()
    }

    /// Forget what the user asked for: it was asked of a session now gone.
    pub(super) fn drop_requests(&mut self) {
        self.fetches.asked.clear();
    }

    /// Act on an answer that has arrived.
    pub(super) async fn deliver(&mut self, fetched: Fetched) {
        let asked = matches!(fetched.route, Route::Latest { .. });
        let (pane, origin) = match fetched.route {
            Route::Latest { pane, origin, seq } => {
                if self.fetches.asked.get(&pane).is_none_or(|a| a.0 != seq) {
                    return;
                }
                self.fetches.asked.remove(&pane);
                (pane, origin)
            }
            Route::Refresh { pane, view } => {
                self.fetches.refreshing.remove(&view);
                (pane, Some(view))
            }
            Route::Recheck { pane, view, seq } => {
                if self
                    .fetches
                    .rechecking
                    .get(&view)
                    .is_none_or(|a| a.0 != seq)
                {
                    return;
                }
                self.fetches.rechecking.remove(&view);
                (pane, Some(view))
            }
            Route::Session { slot, seq } => {
                if self.fetches.session.get(&slot).is_none_or(|a| a.0 != seq) {
                    return;
                }
                self.fetches.session.remove(&slot);
                (fetched.then)(self).await;
                self.flush_replacing();
                return;
            }
        };
        let home = self.current_pane();
        // A closed pane has nothing to show it in.
        if !self.switch_pane(pane) {
            return;
        }
        if self.top_id() == origin {
            (fetched.then)(self).await;
            self.flush_replacing();
        }
        if asked && !self.opening() {
            self.opened();
        }
        if pane != home {
            self.switch_pane(home);
            self.focus_header();
        }
    }

    /// Wait for what the user asked for and has not arrived yet.
    pub(super) async fn settle(&mut self) {
        while !(self.fetches.asked.is_empty()
            && self.fetches.rechecking.is_empty()
            && self.fetches.session.is_empty())
        {
            let Some(fetched) = self.fetches.rx.recv().await else {
                break;
            };
            self.deliver(fetched).await;
        }
    }
}
