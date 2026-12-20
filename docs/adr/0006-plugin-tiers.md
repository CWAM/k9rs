# ADR-0006: Plugin tiers: k9s shell plugins → JSON-RPC → scripting

- Status: Proposed
- Date: 2026-12-20

## Context

k9s plugins are shell commands bound to keys. Their fields are `shortCut`, `scopes`, `command`, `args`,
`background`, `confirm`, `dangerous`, `override`, `overwriteOutput`, `pipes` and `inputs[]`. Commands get
`$NAMESPACE`, `$NAME`, `$COL-<COLUMN>`, `$INPUT_<NAME>` and more. Lens, Freelens and Headlamp have rich JS
extension APIs. Rust options include JSON-RPC subprocesses, Lua (`mlua`, used by yazi), WASM (`wasmtime`/`extism`,
or `wasmi` as zellij uses) and Rhai ([rust-ecosystem §6](../research/rust-ecosystem.md#6-plugin-systems)).

## Decision

- **Tier 0 (v0.5): full k9s `plugins.yaml` compatibility.** Expand variables into argv directly, with no
  `sh -c` unless the plugin's command is a shell. Foreground plugins suspend the TUI. Background plugins run as
  tasks whose output can be viewed. `dangerous` plugins are hidden in read-only mode, and `confirm` is honoured.
- **Tier 1 (v1.x): JSON-RPC 2.0 over stdio extensions.** These are long-lived processes. They receive events
  (selection changed, context changed) and can provide columns, actions and simple views as data, such as tables
  and text. The protocol is versioned in a `k9rs-plugin-api` crate with `#[non_exhaustive]` enums.
  Extensions can be written in any language.
- **Tier 2 (only if asked for): embedded Lua** (`mlua`, sandboxed) for keymap and formatter scripting.
  **WASM is deferred** until a clear need for in-process isolation appears.

## Consequences

- The existing k9s plugin set (flux, argocd, stern, dive, debug-container, helm-diff, …) works on day one.
- JSON-RPC keeps plugin crashes out of the TUI process, at the cost of designing and maintaining a protocol.

## Alternatives considered

- **WASM first:** strong sandboxing, but heavy dependencies and a large host-API design effort (zellij needed protobuf).
- **JS (deno_core):** too heavy and too volatile.
