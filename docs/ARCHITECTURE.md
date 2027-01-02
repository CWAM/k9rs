# Architecture

The code as built. The rationale lives in the [ADRs](adr/) and the
[roadmap](ROADMAP.md#3-architecture-at-a-glance).

## Crate graph

Workspace dependencies (normal dependencies only). There are no back-edges.

```
  k9rs (bin) ─► tui, kube, resources, helm, plugin, config, filter, core
  k9rs-mcp   ─► kube, resources, core            (second binary)

  k9rs-tui       ─► resources, filter, config, core
  k9rs-kube      ─► filter, core                 (+ kube, k8s-openapi, tokio)
  k9rs-resources ─► filter, core
  k9rs-helm      ─► core
  k9rs-plugin    ─► config
  k9rs-config    ─► core
  k9rs-core, k9rs-filter ─► nothing in the workspace

  test and tooling: k9rs-testkit, k9rs-fakeapi (filter, core), k9rs-e2e (kube, tui, core, fakeapi), xtask (k9rs, config)
```

| Crate | What it owns | Rule |
|---|---|---|
| `k9rs-core` | Cross-crate contracts | No cluster I/O, no UI (`fs` is the one module that touches files). |
| `k9rs-filter` | Text, label and label-selector matching | Pure. |
| `k9rs-config` | Config and state formats, paths, k9s import, migrations | No kube. |
| `k9rs-resources` | Descriptors, rendering, action table, tree, diff | **No kube.** Objects arrive as `serde_json::Value`. |
| `k9rs-helm` | Helm release index and decoding, `helm` argv | **No kube.** |
| `k9rs-kube` | Cluster access | **No UI.** |
| `k9rs-plugin` | k9s shell plugins and `$VAR` expansion | |
| `k9rs-tui` | Widgets and the TEA loop | **No kube.** Speaks `Action`. The `tui → resources` edge is for the view data models (tree, diff and the like). |
| `k9rs` (bin) | Wiring and user flows | The only crate that joins data plane and UI for the TUI. |
| `k9rs-mcp` | MCP server over stdio or Streamable HTTP | Headless; a second consumer of `kube` and `resources`. |
| `k9rs-testkit` | Snapshot and mock-client helpers | Dev-dependency only. |
| `k9rs-fakeapi` | In-memory API server | Tests and `cargo xtask demo`. |
| `k9rs-e2e` | End-to-end and PTY tests | Not published. |
| `xtask` | `ci`, `e2e`, `bench`, `demo`, `schema`, `completions`, `man`, `licenses` | Not published. |

## Where each feature lives

| Feature | Data / logic | UI and wiring |
|---|---|---|
| Resource tables, custom columns | `resources` (`descriptors/builtin.yaml`, `registry`) | `tui::table_view`, `bin::live` |
| Commands, drill-down | — | `bin::command`, `bin::drill` |
| Filtering | `filter` | `tui::prompt`, `tui::table_view` |
| YAML, highlighting | — | `tui::detail`, `tui::syntax`, `bin::controller` |
| Describe (TUI and MCP) | `kube::fetch::describe_related`, `resources::describe` | `tui::detail`, `bin::controller`, `mcp` |
| Secret decode | — | `bin::secret` |
| Actions (delete, scale, drain, …) | `resources::actions`, `kube::ops` | `bin::actions`, `tui::dialog` |
| Flux CD and Argo CD actions ([ADR-0012](adr/0012-gitops-actions.md)) | `resources::actions`, `resources::funcs::gitops`, `kube::ops::gitops` | `bin::actions::gitops`, `bin::keys` (keys local to their kinds) |
| Edit | `kube::ops` | `bin::editor` |
| Logs | `kube::logs` | `bin::logs`, `tui::log_view`, `tui::log_json`, `tui::log_jaq` |
| Shell, attach, node shell | `kube::exec` | `bin::shell` |
| File copy (`t`, `:cp`) | `kube::ops::copy` | `bin::cp` |
| Create and apply manifests | `kube::ops::create` | `bin::create` |
| Debug containers | `kube::ops::debug` | `bin::debug` |
| Port-forward | `kube::portforward`, `config::state` | `bin::pf` |
| Plugins | `plugin` | `bin::plugin_exec` |
| Skins | `config::k9s` | `tui::theme`, `bin::theme_setup` |
| Favourite namespaces | `config::state` | `bin::favorites` |
| Helm | `helm` | `bin::helm_view` |
| Xray | `resources::tree` | `tui::tree_view`, `bin::xray` |
| Diff | `resources::diff` | `bin::diff_view` |
| k9s import, migrations | `config::import`, `config::migrate` | `bin::import_ui`, `bin::startup` |
| MCP | `kube`, `resources` | `mcp` |
| `--check`, `--snapshot`, `info` | `bin::live` (`once`), `tui::ordered_rows` | `bin::headless` |
| Pulses, capacity | `resources::capacity` | `tui::charts`, `bin::pulses`, `bin::capacity_view` |
| Related objects (`o`, `f`, `shift-j`, `z`) | `resources::actions` | `bin::controller::related` |
| Why (`shift-y`, `:why`) | `resources::why`, `kube::fetch::why_related` | `tui::findings`, `bin::why_view`, `bin::controller::why` |
| Timeline (`shift-t`, `:timeline`) | `resources::timeline` | `tui::findings`, `bin::why_view` (fed by `bin::live`), `bin::controller::why` |
| Config and kubeconfig watching | `config` | `bin::kubeconfig_watch` |
| TLS workarounds (ADR-0016) | `kube::tls` (client built around a changed rustls config; `tls::builder` follows kube 5.3), `config::k9s::ContextTls` | `bin::cli`, `bin::controller::gaps::connect_options`, `bin::controller::connect`, `mcp` |

## Files on disk

Paths come from `k9rs_config::paths` only ([ADR-0011](adr/0011-state-and-per-context-config-layout.md)).

| File | Contents |
|---|---|
| `<config>/config.yaml` | `k9s:` (imported settings) and `k9rs:` (k9rs-only keys) |
| `<config>/clusters/<cluster>/<context>/{config,aliases,hotkeys,plugins}.yaml` | Per-context config and companion files, k9s format; `config.yaml` may add `k9rs:` (k9rs-only keys: `tls`) |
| `<state>/screen-dumps/<cluster>/<context>/` | Saved logs and tables saved with `ctrl-s` (`screenDumpDir` moves it) |
| `<config>/{aliases,views,plugins,hotkeys,jumps}.yaml`, `skins/`, `plugins/` | k9s formats |
| `<config>/keymap.yaml` | Key remapping (k9rs only) |
| `<config>/import.lock` | What was imported from where |
| `<state>/state.yaml` | Per context: namespace, view, favourites, saved port-forwards |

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
| `ConnState { Connecting, Live, Reconnecting{attempt}, Stale{since}, Forbidden(String), Failed(String) }` | `k9rs_core::event` | |
| `Action` (TEA) | `k9rs_core::action` | `Quit, Tick, Render, Resize, Key(Key), Navigate(Gvr, Scope), SetFilter, Command, Error, Status, SetColumns, TableDelta, ConnState` (the session), `ViewConn(Gvr, ConnState)` (one view's watch). No crossterm types. |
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
    │  list+watch (bookmarks, backoff), one shared watch per (GVR, scope)
    ▼
 k9rs-kube      ReflectorManager::subscribe(&Gvr, &Scope) -> SharedSubscription
    │            yields WatchEvent (raw serde_json::Value objects)
    ▼
 k9rs (bin)     live::run — one task per open table view
    │            ├─ client-side RowFilter (label selector / node / owner / pod)
    │            ├─ Descriptor::render(&Value, RenderCtx{metrics}) -> Row
    │            │   (kinds without a descriptor: a custom resource takes its columns from its
    │            │    definition and follows the watch; others list the server-side Table on change)
    │            ├─ CPU/MEM columns presented as ColumnKind::Cpu/Memory
    │            └─ batches Init…InitDone → Reset, Apply → Upsert, Delete → Delete per 50 ms
    ▼
 Action::SetColumns / TableDelta(view_gvr, delta)  over App::action_sender()
    ▼
 k9rs::root::Root → k9rs-tui Shell → TableView → draw (only when dirty)
```

Control flows the other way through `k9rs::msg`: `Root` turns keys into
`CtlMsg` (`Command`, `Select{key,intent}`, `Closed`, `On`) and the `AppController`
answers with `UiCmd` (push table/detail, header, completions) plus data actions.

* **Controller** (`AppController`): owns the `ClusterSession`, `Discovery`
  (cached on disk, refreshed per group when CRDs/APIServices change),
  `MetricsClient`, `AccessCache`, `Registry`, user aliases and the active
  namespace (persisted per context in `state.yaml`). Metrics are subscribed only
  when the descriptor `uses_metrics()`. Its state and message loop are in
  `controller.rs`; each concern is an `impl` block in a module under
  `controller/` (`commands`, `tables`, `pages`, `select`, `detail`,
  `log_views`, `namespaces`, `header`, `stack`, …).
* **Views** get a unique GVR (`k9rs.view/<id>/<resource>`) so two pod tables on the
  stack never receive each other's deltas. The controller keeps a parallel
  stack and the two name views by `ViewId`: `UiCmd::Tag` precedes every push,
  `CtlMsg::Closed` reports popped views (which aborts their tasks) and a key
  pressed in a view arrives as `CtlMsg::On`. A push onto, or new text for, a
  view that is gone is dropped. What a key asks the API server for is fetched
  in a task (`controller::fetches`) and shown only if its view is still on
  top, so the loop keeps taking messages. Connecting to a context, discovering a
  changed API group again and re-asking about permissions run the same way
  (`controller::connect`); a connection is not tied to a view, and switching
  again gives up the one in progress.
* **Commands** (`:pods kube-system -l app=x /re @ctx`, `:ctx`, `:ns`, `:aliases`,
  `:crd`, `:q`) are parsed once, in `k9rs::command`.
* **Drill-down** (`k9rs::drill`): pod → containers, workloads/services → pods by
  selector, node → pods on the node, cronjob → owned jobs, namespace → switch
  namespace, CRD → its resources. `y`/`d` open YAML / describe (`resources::describe`).
* Keys a view does not bind come back to `Root`, which handles view keys
  (`y d l p x c q`) and sends the rest to the controller, where the action
  table (`resources::actions`) and plugins decide. The flows are in
  `bin::actions`: `service` and `dispatch` take the key, then one module per
  action family (`delete`, `scale`, `drain`, `rollout`, …).
* **Read-only** (`--readonly`, `k9s.readOnly`, per context; precedence in
  `k9rs_config::read_only_mode`, shared with the MCP server) removes mutating
  actions in `available_actions`. Every flow that changes the cluster, those
  outside the action table included, also asks `actions::Io::writable` after its
  last dialog; a new one must too.
* **Errors** never panic: they go to the flash line; a failed connect shows the
  contexts table plus the error and `q` still quits.

### The TEA loop (`k9rs-tui`)

`App::run` multiplexes with `tokio::select!`: the crossterm `EventStream`, the
action channel, a 1 s tick and a render timer (at most 60 frames a second). `App::update(&Action)` is
a pure state transition (no I/O), so it is unit-testable. A redraw happens only
when dirty: every action except `Tick` marks dirty, and a component can return
`Action::Render` to request one. `Component::handle_action` returns follow-up
actions, which are queued rather than handled recursively.

## One owner per concept (ADR-0008)

| Concept | Owner |
|---|---|
| Resource registry (GVR → descriptor) | `k9rs_resources::Registry` |
| Which kind a typed word names | `bin::command::resolve_kind` |
| The namespaces a context starts with | `bin::nsstate::starting` |
| Computed status functions (pod status, ready, …) | `k9rs_resources::funcs` |
| Action table (what each kind can do, and the keys) | `k9rs_resources::actions::ACTIONS` |
| Navigation key bindings | `k9rs_tui::keymap` (table overrides: `bin::actions::table_keymap`) |
| Every built-in key, `keymap.yaml`, presets | `bin::keys` (a remapped key is translated to its default key in `Root`) |
| `:` commands (parser, help, palette, completion) | `bin::command::COMMANDS` |
| `:` command grammar | `k9rs::command` |
| Filter engine and smart case | `k9rs_filter::FilterSpec`, `find_literal` |
| When an event happened | `k9rs_core::event_time` |
| Why an object is unhealthy (findings) | `k9rs_resources::why::diagnose` (status logic from `funcs`) |
| An object's state changes this session | `k9rs_resources::timeline` (`transitions`, bounded `Timeline`; the session's one store is `bin::why_view::SharedTimeline`, owned by the controller) |
| Raw-object identity, type meta, `str_at`, YAML | `k9rs_core::json` |
| `~` expansion; replacing a file atomically | `k9rs_core::fs::{expand_home, write_atomic}` |
| Kubeconfig paths and patterns | `k9rs_kube::Kubeconfigs` |
| May a pod take a port-forward? | `k9rs_kube::portforward::pod_is_ready` (typed `Pod`; not the `READY` cell) |
| Read-only and Running check before a session in a pod | `bin::shell::running_pod` |
| Latest-wins background jobs | `k9rs_tui::jobs` |
| `Quantity` and time/age formatting | `k9rs_core::quantity`, `k9rs_core::value` |
| File locations, per-context config path | `k9rs_config::paths` |
| Reading a per-context `config.yaml` | `k9rs_config::load_context_file` (`load_context_config` reads through it) |
| Building the kube client; TLS workarounds | `k9rs_kube::tls::client` (`Client::try_from` when every switch is off) |
| `state.yaml` reading and writing | `k9rs_config::state::StateFile` |
| Label selectors: parsing, matching, JSON object ↔ string | `k9rs_filter::{LabelSelector, selector_string, equality_selector, labels_of}` |
| GET of JSON documents; event lists by involved object | `k9rs_kube::fetch::{get_json, list_events}` |
| Access reviews | `k9rs_kube::rbac` (`AccessCache::can_i` fails open; `review_access` reports errors; `watch_permissions` drops answers when RBAC changes) |
| `metrics.k8s.io` quantities → usage samples | `k9rs_resources::{pod_usage, node_usage}` |
| Hiding `managedFields` from a reader | `k9rs_resources::strip_managed_fields` |
| Keeping Secret values out of views (TUI and MCP) | `k9rs_resources::redact` |
| Tabs, panes and focus | `k9rs_tui::layout::Layout` (views per pane: `Shell`; per-pane controller state: `bin::controller::panes`) |
| Terminal setup, restore, panic hook | `k9rs_tui::terminal` |
| Crossterm → `Action` mapping | `k9rs_tui::input` |

If you are about to write a second one of these, extend the owner instead. File
watching is `bin::kubeconfig_watch`, which config files use too.

## Testing

* Unit tests live next to the code.
* Screens: render a `Component` with `k9rs_testkit::render_to_string` and
  `insta::assert_snapshot!` (snapshots in `src/snapshots/`, committed).
* Kube without a cluster: `k9rs_testkit::fake_api::mock_client()` for scripted
  request/response pairs; `k9rs-fakeapi` for a stateful server with watch, logs,
  exec, attach and port-forward.
* The real binary: PTY tests in `crates/k9rs-e2e/tests/it/pty_*.rs`.
* Real clusters: `cargo xtask e2e` (kind) and `cargo xtask bench` (KWOK);
  `cargo xtask bench --compare` measures k9s, k9rs and sofka side by side
  ([benchmark.md](benchmark.md)).

See [CONTRIBUTING.md](../CONTRIBUTING.md#testing-locally).
