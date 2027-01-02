# ADR-0013: Why and timeline are evidence rules and an in-memory log fed by the watches

- Status: Proposed
- Date: 2027-01-02

## Context

Finding out why an object is unhealthy takes several views in k9s: describe,
the events, the pods of the workload, their containers' last state. sofka
(https://github.com/nklmilojevic/sofka, MIT OR Apache-2.0) answers it in one
view ("Explain") and keeps a per-object log of state changes ("Timeline").
k9rs takes both ideas, written anew: `:explain` already names the schema
browser, so the first becomes **Why**.

Two questions shape it: where the rules live, and what a per-object change log
costs on the watch path, which at 50k pods is the hottest code in the app.

## Decision

- **Rules are pure and in `k9rs-resources`.** `why::diagnose(gvr, obj,
  &Related, now)` turns an object and its evidence into leveled findings. It
  reuses `funcs` (pod status, readiness, workload health) instead of restating
  them. Evidence is gathered by `k9rs_kube::fetch::why_related`, which keeps a
  reason for each list it could not read, so a `403` reads "unknown
  (forbidden)", never "none". No AI, nothing but the API server.
- **The timeline is fed by the table watches, not by its own.** Each table's
  watch task hands the version it replaces and the new one to the session's
  `SharedTimeline` (one per controller, cleared on a context switch).
  `timeline::change` compares them before the lock is taken: identical JSON or
  an unchanged `resourceVersion` stops there, and otherwise only the few
  fields it compares are decoded from the packed JSON (`PackedObject::json`).
  Initial lists and relists are not changes. Entries remember the
  `(uid, resourceVersion)` they came from, so two views of one object record a
  change once.
- **Bounded and in memory:** 50 entries per object, 2000 objects, the least
  recently changed dropped first.

## Consequences

- The timeline covers only what views were watching while open, and starts
  empty in every session and context; the empty view says so.
- Each update of a watched object costs two partial decodes when its JSON
  changed; `cargo xtask bench --fake --guard` stays within its budgets.
- Adding a kind to Why is a function in `why.rs` and, where it needs other
  objects, a list in `why_related`.

## Alternatives considered

- **A watch of its own for the timeline** (what a cluster-wide timeline would
  need): a second copy of every object, and nothing for kinds no view shows
  anyway. Left for later, with persistence (Phase 4 event retention).
- **Keeping the last snapshot of every object** instead of decoding the
  previous version: memory for every watched object at 50k pods, for a
  comparison the store's previous version already allows.
- **Rules as descriptor data:** the findings follow references between
  objects (selectors, owners, claims, ports) that the descriptor language does
  not express.
