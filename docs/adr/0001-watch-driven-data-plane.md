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

## How each kind of change is detected

The Kubernetes API can stream changes. A client lists a kind once and gets a `resourceVersion`.
It then keeps a long-lived **watch** open, and the API server pushes `ADDED`, `MODIFIED` and
`DELETED` events as they happen. kube-runtime's `watcher` handles the hard parts: bookmarks keep the
`resourceVersion` fresh, an expired version (`410 Gone`) triggers a relist, disconnects back off and
reconnect, and streaming lists (`sendInitialEvents`) are used where the server supports them.
Not everything is watchable, so each source of change gets its own mechanism:

| What changes | How k9rs notices | Typical delay |
|---|---|---|
| Objects of a kind on screen (pods, deployments, CRs…) | Watch stream events go into the shared reflector store, which sends row deltas to the view | < 1 s |
| Kinds not on screen | Not watched, so they cost nothing. A watch starts when a view opens and stays warm for a grace period after it closes | — |
| CRDs and API groups added or removed | Watch `CustomResourceDefinition` and `APIService` objects, then re-run discovery for the affected group only | < 1 s |
| Helm releases | Metadata-only watch on Secrets labelled `owner=helm`. A release body is decoded only when opened (fixes #4375) | < 1 s |
| CPU and memory metrics | `metrics.k8s.io` has no watch, so it is polled, and only while a metrics column or chart is visible. The default interval is 15 s, matching metrics-server's default resolution, and it can be configured | 15 s |
| Logs | A follow stream per container. On disconnect, reconnect with `sinceTime` from the last line seen | < 1 s |
| Time-based columns (AGE, LAST SEEN) | A local 1 s tick re-formats only the visible cells. No network | 1 s |
| Your permissions (RBAC) | Cached `SelfSubjectAccessReview` answers, dropped on a context switch, on any `403`, when a Role or binding changes (metadata watch), and after 5 min (1 min where those cannot be watched) | ≤ 1 s watched, ≤ 1 min otherwise |
| Kubeconfig files and k9rs config | A file watcher (`notify`) on every referenced kubeconfig and the config dir. Contexts, skins and keymaps reload live. Credentials refresh through exec plugins on a `401` | < 1 s |
| Connection loss | Watch errors and timeouts switch the status bar to *reconnecting…* or *stale since 14:02:11*. Rows are dimmed, not cleared, until the stream resumes | — |

**Scope choice:** when RBAC allows a cluster-wide list, k9rs keeps one all-namespaces watch per kind
and filters locally, so switching namespace is instant. Without that permission, or when a kind holds
more than a configurable object count (default 100k), it watches per namespace instead.

**From event to pixels:** watch events are batched per frame. A rollout that fires thousands of events
causes one redraw, not thousands. A changed row marks the view dirty, and the render loop draws at most
`fps` (default 30) frames per second, and only when something changed. An idle cluster costs no CPU.

## Consequences

- Steady state makes **zero list calls**. The Phase 1 exit criteria measure this with apiserver audit logs.
- Memory scales with watched kinds × objects. Mitigation: metadata-only watches, and evicting watches that are not used.
- More moving parts than polling. Mitigation: the `k9rs-testkit` fake API server drives scripted watch events, including `410 Gone` relists.
- Store secondary indexes (by namespace, owner, node) are ours to build. kube-rs `Store` is a keyed map only.

## Alternatives considered

- **Poll with `list`** (kdash, kubetui): simplest, but the API load and latency are what k9s users already complain about.
- **Port client-go informers as they are:** this is effectively what kube-runtime already is, with a resync we don't need.
