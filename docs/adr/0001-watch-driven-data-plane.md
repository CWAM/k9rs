# ADR-0001: Watch-driven data plane on kube-runtime reflectors

- Status: Proposed
- Date: 2026-12-20

## Context

k9s polls its own cache. Every 2 s, `model.Table.updater` re-lists from informers, re-renders **every row**,
then diffs against the last snapshot. Generic kinds and CRDs skip informers and re-list from the API
server on every tick with `as=Table`. Metrics are fetched on every tick, and a namespace switch tears down all
informers ([k9s-architecture §7](../research/k9s-architecture.md#7-performance--concurrency-model)).
Users report slowness at 13k pods (#1462), API-server load (#1715), multi-GB Helm fetches (#4375),
full-object secret lists (#4248), and log streams that drop lines or stall (#1228, #1399).

kube-rs 5.3 provides `watcher` (with streaming lists and bookmarks), `reflector::Store`, `metadata_watcher`,
and a fan-out `ReflectHandle` (`unstable-runtime`). The two existing Rust TUIs, kdash and kubetui, both
poll with `list` ([rust-ecosystem §1](../research/rust-ecosystem.md#1-kubernetes-client)).

## Decision

1. A `ReflectorManager` in `k9rs-kube` owns **one shared watch per (GVK, scope)**. Views subscribe and
   receive `Delta { upserts, deletes }` over a channel. Watches are reference-counted and stay warm
   for a short grace period after the last subscriber leaves, so moving between views is instant.
2. When a descriptor's columns need only metadata (secrets, configmaps, most "all kinds" browsing),
   use `metadata_watcher`. Upgrade to a full-object watch only when a detail view needs the body.
3. Kinds without a descriptor: get columns from a one-time server-side `Table` request, then keep
   rows fresh from the watch stream. Re-fetch the Table only for kinds that declare
   `additionalPrinterColumns`, debounced.
4. Rows are formatted **lazily, for the visible window only**. Sort keys are typed (`Quantity`, `Duration`,
   `i64`) and computed once per upsert.
5. Metrics (`metrics.k8s.io`) run on their own, slower, cached timer, and are joined at render time.
6. A context or namespace change creates a new `ClusterSession` and drops the old one. Nothing global is reset.
7. Logs: one task per container stream feeds a bounded ring buffer. Drops are counted and shown.
   Reconnect resumes with `sinceTime` from the last seen timestamp.

## Consequences

- Steady state makes **zero list calls**. The Phase 1 exit criteria measure this with apiserver audit logs.
- Memory scales with watched kinds × objects. Mitigation: metadata-only watches, and evicting watches that are not used.
- More moving parts than polling. Mitigation: the `k9rs-testkit` fake API server drives scripted watch events, including `410 Gone` relists.
- Store secondary indexes (by namespace, owner, node) are ours to build. kube-rs `Store` is a keyed map only.

## Alternatives considered

- **Poll with `list`** (kdash, kubetui): simplest, but the API load and latency are what k9s users already complain about.
- **Port client-go informers as they are:** this is effectively what kube-runtime already is, with a resync we don't need.
