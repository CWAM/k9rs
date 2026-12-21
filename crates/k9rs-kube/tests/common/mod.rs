//! Shared helpers for integration tests.
#![allow(dead_code, missing_docs)]

use std::time::Duration;

use k9rs_core::WatchEvent;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

pub fn pod(ns: &str, name: &str, rv: &str) -> Value {
    json!({"apiVersion":"v1","kind":"Pod",
        "metadata":{"name":name,"namespace":ns,"resourceVersion":rv,"uid":format!("{ns}-{name}")}})
}

/// Receive events until `pred` matches, returning everything seen. Fails after 5 s.
pub async fn recv_until(
    rx: &mut UnboundedReceiver<WatchEvent>,
    mut pred: impl FnMut(&WatchEvent) -> bool,
) -> Vec<WatchEvent> {
    let mut seen = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out; saw {seen:#?}"))
            .expect("channel closed");
        let done = pred(&ev);
        seen.push(ev);
        if done {
            return seen;
        }
    }
}

pub fn names(events: &[WatchEvent]) -> Vec<String> {
    let mut v: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            WatchEvent::InitApply(o) | WatchEvent::Apply(o) => {
                Some(o["metadata"]["name"].as_str()?.to_owned())
            }
            _ => None,
        })
        .collect();
    v.sort();
    v
}

pub fn is_init_done(e: &WatchEvent) -> bool {
    matches!(e, WatchEvent::InitDone)
}
