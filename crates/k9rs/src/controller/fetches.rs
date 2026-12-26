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

    /// Act on an answer that has arrived.
    pub(super) async fn deliver(&mut self, fetched: Fetched) {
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
        if pane != home {
            self.switch_pane(home);
            self.focus_header();
        }
    }

    /// Wait for what the user asked for and has not arrived yet.
    pub(super) async fn settle(&mut self) {
        while !self.fetches.asked.is_empty() {
            let Some(fetched) = self.fetches.rx.recv().await else {
                break;
            };
            self.deliver(fetched).await;
        }
    }
}
