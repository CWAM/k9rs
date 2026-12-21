# Architecture

This is the Phase 0 architecture as built. The rationale lives in the
[ADRs](adr/) and the [roadmap](ROADMAP.md#3-architecture-at-a-glance).

## Crate graph

Arrows point from a crate to what it depends on. There are no back-edges.

```
                         k9rs (bin)
        ┌──────────┬────────┴───────┬───────────┐
        ▼          ▼                ▼           ▼
    k9rs-tui   k9rs-config     (Phase 1: k9rs-kube, k9rs-resources, k9rs-plugin)
        │          │
        ▼          ▼
    k9rs-core ◄── k9rs-kube ── kube, k8s-openapi, tokio
        ▲   ▲
        │   └── k9rs-resources  (serde_json only — no kube)
        │       k9rs-filter     (regex, nucleo-matcher)
        │       k9rs-plugin ──► k9rs-config
        └─────── k9rs-testkit   (dev only: ratatui TestBackend, insta, fake API)
```

| Crate | Depends on (workspace) | Rule |
|---|---|---|
| `k9rs-core` | — | No I/O, no UI. Defines every cross-crate contract. |
| `k9rs-filter` | — | Pure text matching. |
| `k9rs-config` | — | serde types, JSON Schema, platform paths. |
| `k9rs-resources` | core | **No kube dependency.** Objects arrive as `serde_json::Value`. |
| `k9rs-kube` | core | **No UI dependency.** Can power headless subcommands. |
| `k9rs-plugin` | config | Plugin model and `$VAR` expansion. |
| `k9rs-tui` | core | **No kube dependency.** Speaks `Action`, never crossterm, to the rest of the app. |
| `k9rs-testkit` | — | Dev-dependency only. |
| `k9rs` (bin) | config, tui (+ kube, resources, plugin in Phase 1) | The **only** crate that sees both the data plane and the UI. |
| `xtask` | — | Not published. `cargo xtask ci`, `cargo xtask schema`. |

Edges are added when code uses them (`cargo-machete` fails the build on unused
dependencies). `k9rs-tui` will gain `k9rs-filter` when the filter prompt lands;
`k9rs-jobs` and `k9rs-highlight` from the roadmap are not created yet (rule of
thumb: split a crate only with a clean API and a second consumer).

## Core contracts (`k9rs-core`)

Parallel work codes against these. Changing them needs an ADR or at least a
review from every crate owner.

| Type | Path | Notes |
|---|---|---|
| `Gvr { group, version, resource }` | `k9rs_core::gvr` | `Display`/`FromStr`: `v1/pods`, `apps/v1/deployments`. `api_version()` gives `apps/v1`. Well-known ctors: `Gvr::pods()`, `deployments()`, `crds()`…, `well_known()`, `with_resource(..)`. |
| `Scope { Cluster, Namespace(String), AllNamespaces }` | `k9rs_core::gvr` | Default is `AllNamespaces`. |
| `ObjectKey { gvr, namespace: Option<String>, name }` | `k9rs_core::object` | `ObjectKey::from_value(&gvr, &json)`. Displays as `ns/name`. |
| `Quantity` | `k9rs_core::quantity` | Nano-units in an `i128`: all SI/binary/exponent suffixes, `Ord`, `checked_add/sub`, `ratio`, `as_bytes/as_f64`, k9s formatters `format_cpu_k9s`/`format_mem_k9s` plus `format_cpu`/`format_mem`. `parse`, `Display`, `from_milli`, `as_milli` unchanged. |
| `CellValue { Text, Int, Quantity, Timestamp, Duration, Percent, Bool, Missing }` | `k9rs_core::value` | `sort_cmp` is a total order, `Missing` last. `display(now)` renders ages (apimachinery `HumanDuration`, `<unknown>` for epoch). `parse_typed(kind, &str)`. |
| `ColumnSpec { name, wide, align, kind }`, `Align`, `ColumnKind` | `k9rs_core::table` | |
| `Row { key, cells, health, labels }`, `Health { Ok, Warn, Error, Completed, Unknown }` | `k9rs_core::table` | `cells` is index-aligned with the columns. |
| `Delta { Reset(Vec<Row>), Upsert(Vec<Row>), Delete(Vec<ObjectKey>) }` | `k9rs_core::table` | `Delta::apply(&mut Vec<Row>)`; `RowStore` (IndexMap, O(1) upsert/delete) is the single owner of applying deltas; `sort_rows(rows, col, desc)` (Missing last, `(ns, name)` tiebreak). |
| `WatchEvent { Init, InitApply(Value), InitDone, Apply(Value), Delete(Value), Status(ConnState) }` | `k9rs_core::event` | Mirrors kube's `watcher::Event` with raw objects. |
| `ConnState { Connecting, Live, Reconnecting{attempt}, Stale{since}, Failed(String) }` | `k9rs_core::event` | |
| `Action` (TEA) | `k9rs_core::action` | `Quit, Tick, Render, Resize, Key(Key), Navigate(Gvr, Scope), SetFilter, Command, Error, Status, SetColumns, TableDelta, ConnState`. No crossterm types. |
| `Key { code: KeyCode, ctrl, alt, shift }` | `k9rs_core::action` | Terminal-agnostic. `k9rs-tui::input` maps crossterm → `Action`. |
| `Error` | `k9rs_core::error` | `InvalidGvr`, `InvalidQuantity`. Other crates define their own error enums. |

**Why core depends on `serde_json`:** raw objects travel from `k9rs-kube` to
`k9rs-resources` as `serde_json::Value`, and `WatchEvent` lives in core so all of
`kube`, `resources`, `tui` and the binary share one definition. `Value` is
lighter and more stable than kube/k8s-openapi types, and keeps both sides
independent of each other.

**Why `jiff` and not `chrono`:** it has a cleaner API for what we need
(`Timestamp`, `SignedDuration`, civil time without footguns), is what the ratatui
ecosystem is moving to, and has one `Timestamp` type instead of chrono's
`DateTime<Tz>` family. Core re-exports `Timestamp` and `SignedDuration` so no
other crate chooses a time library on its own. kube-rs uses `k8s-openapi`'s time
type; the conversion happens only in `k9rs-kube` and, via RFC 3339 strings, in
`k9rs-resources`.

## Data flow

```
 API server
    │  watch (HTTP stream, bookmarks, backoff)
    ▼
 k9rs-kube      ClusterSession::subscribe(&Gvr, &Scope) -> Subscription
    │            yields WatchEvent (raw serde_json::Value objects)
    ▼
 k9rs (bin)     joins the three: for each event
    │            ├─ k9rs-resources::Descriptor::render(&Value) -> Row
    │            └─ builds Delta (Init…InitDone → Reset, Apply → Upsert, Delete → Delete)
    ▼
 Action::TableDelta(gvr, delta)   sent over App::action_sender()
    ▼
 k9rs-tui       App (TEA loop) -> Component::handle_action -> draw (only when dirty)
```

The TUI never sees a Kubernetes type and the data plane never sees a widget.
Time-based columns re-render from a local 1 s `Action::Tick`, with no network.
Phase 0 wires none of this end to end (the binary shows a placeholder screen);
each hop exists and is tested in isolation.

### The TEA loop (`k9rs-tui`)

`App::run` multiplexes with `tokio::select!`: the crossterm `EventStream`, the
action channel, a 1 s tick and a ~30 fps render timer. `App::update(&Action)` is
a pure state transition (no I/O), so it is unit-testable. A redraw happens only
when dirty: every action except `Tick` marks dirty, and a component can return
`Action::Render` to request one. `Component::handle_action` returns follow-up
actions, which are queued rather than handled recursively.

## One owner per concept (ADR-0008)

| Concept | Owner |
|---|---|
| Resource registry (GVR → descriptor) | `k9rs_resources::Registry` |
| Computed status functions (pod status, ready, cpu %) | `k9rs-resources` (one `pod_status()`; added in Phase 1) |
| Action table (what each kind can do, and the keys) | `k9rs-resources` descriptors + `k9rs-tui` keymap (Phase 1) |
| File-watch service (kubeconfig, config, skins) | `k9rs-kube`/`k9rs-config` single `notify` service (Phase 1) |
| Filter engine | `k9rs_filter::FilterSpec` |
| Job runner (latest-wins async work) | `k9rs-jobs` (Phase 1) |
| `Quantity` and time/age formatting | `k9rs_core::quantity`, `k9rs_core::value::format_age` |
| File locations (config, state, logs) | `k9rs_config::paths` |
| Terminal setup, restore, panic hook | `k9rs_tui::terminal` |
| Crossterm → `Action` mapping | `k9rs_tui::input` |

If you are about to write a second one of these, extend the owner instead.

## Testing

* Unit tests live next to the code.
* Screens: render a `Component` with `k9rs_testkit::render_to_string` and
  `insta::assert_snapshot!` (snapshots in `src/snapshots/`, committed; review with `cargo insta review`).
* Kube without a cluster: `k9rs_testkit::fake_api::mock_client()` returns a
  `kube::Client` backed by `tower_test::mock`; the test scripts request/response
  pairs on the returned handle. For streaming and WebSocket tests a `wiremock`
  variant is planned. Real-cluster tests (kind, KWOK at 50k pods) are Phase 0
  items not done yet.
