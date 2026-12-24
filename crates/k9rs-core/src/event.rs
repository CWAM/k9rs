//! Raw watch events, emitted by `k9rs-kube` per subscription, and the reading
//! of Kubernetes `Event` objects.

use jiff::Timestamp;
use serde_json::Value;

/// When a Kubernetes event last happened, whichever API wrote it.
pub fn event_time(e: &Value) -> Option<Timestamp> {
    [
        "/series/lastObservedTime",
        "/lastTimestamp",
        "/eventTime",
        "/firstTimestamp",
        "/metadata/creationTimestamp",
    ]
    .iter()
    .find_map(|p| e.pointer(p)?.as_str()?.parse().ok())
}

/// Health of the connection behind a subscription or session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnState {
    /// Establishing the first connection.
    #[default]
    Connecting,
    /// Streaming normally.
    Live,
    /// Lost the stream; retrying. Rows are dimmed, not cleared.
    Reconnecting {
        /// Consecutive failed attempts.
        attempt: u32,
    },
    /// Data is older than `since`.
    Stale {
        /// When the last event arrived.
        since: Timestamp,
    },
    /// The API server refused to list or watch (`403`); the message is the
    /// server's. Not retried.
    Forbidden(String),
    /// Unrecoverable; message is user-facing.
    Failed(String),
}

/// What a watch subscription yields. Mirrors `kube::runtime::watcher::Event`
/// but carries raw objects so `k9rs-resources` and `k9rs-tui` need no kube types.
///
/// A fresh (re)list is `Init`, then `InitApply` per object, then `InitDone`.
#[derive(Debug, Clone, PartialEq)]
pub enum WatchEvent {
    /// A (re)list started; discard buffered init state.
    Init,
    /// An object from the (re)list.
    InitApply(serde_json::Value),
    /// The (re)list is complete; the buffered set replaces all rows.
    InitDone,
    /// An object was added or modified.
    Apply(serde_json::Value),
    /// An object was deleted (last known state).
    Delete(serde_json::Value),
    /// Connection state changed.
    Status(ConnState),
}
