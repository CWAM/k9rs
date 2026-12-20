# ADR-0002: Descriptor-driven resources and actions as data

- Status: Proposed
- Date: 2026-12-20

## Context

In k9s, a resource kind lives in up to six places: a `render/*.go` file (41 of 50 repeat the same
boilerplate), a `dao` accessor, an entry in each of 4 registries, a `view/*.go` constructor, and an extender
decorator chain that adds key bindings. `logOptions` is re-implemented in 6 views and `GetInstance` in 7 DAOs
([k9s-architecture §6](../research/k9s-architecture.md#6-redundancy--code-smells-worth-not-carrying-over)).
Users already describe custom columns declaratively in `views.yaml` (#755, the most-wanted request).

## Decision

A resource kind is a **descriptor**: data, plus references to a few named Rust functions.

```yaml
# built-in, embedded at compile time; same syntax users write in views.yaml
- gvr: v1/pods
  columns:
    - { name: NAMESPACE, path: .metadata.namespace, when: all-namespaces }
    - { name: NAME,      path: .metadata.name }
    - { name: READY,     fn: pod_ready }
    - { name: STATUS,    fn: pod_status, color: status }
    - { name: RESTARTS,  fn: pod_restarts, type: int }
    - { name: CPU,       fn: cpu_usage, type: quantity, metrics: true }
    - { name: NODE,      path: .spec.nodeName, wide: true }
    - { name: AGE,       path: .metadata.creationTimestamp, type: age }
  health: pod_health
  default_sort: AGE:desc
  capabilities: [logs, exec, attach, port_forward, delete, describe, edit, debug]
  enter: { show: containers }
```

- `k9rs-resources` holds one registry: built-in descriptors, merged with discovery, then with user
  `views.yaml`. Kinds without a descriptor use server-side `Table` columns.
- Computed columns are a small set of named functions (`pod_status`, `pod_ready`, `node_roles`,
  `cpu_pct_of_request`, …). Each concept is implemented **once** and shared by the table, health,
  pulses, xray and sanitize.
- **Actions as data.** One action table `{ id, default_key, label, requires: capability, verb (for RBAC), dangerous, handler }`.
  Keymaps, plugins and hotkeys add to it or override it. Read-only mode and RBAC filter it in one place.
  There are no decorator chains.
- Views are generic (`TableView`, `DetailView`, `LogView`, `TreeView`). A kind gets custom UI only through
  a descriptor hook, never a new view type.

## Consequences

- Adding a kind means adding one descriptor. The ~40 render files and ~40 view constructors from k9s
  become roughly 1.5k lines of descriptors plus ~30 computed functions.
- User custom columns and built-in columns share one code path, so both get typed sorting (fixes #3793, #4423).
- Descriptor mistakes appear at runtime, not compile time. Mitigation: descriptors are validated at build time
  by a `build.rs`/xtask check against the JSON Schema and the list of known function names, plus snapshot tests per kind.

## Alternatives considered

- **A trait per kind** (`impl Resource for Pod`): type-safe, but it brings back the per-kind file explosion.
- **Only server-side Table columns:** too limited for pods and nodes (metrics, health colouring).
