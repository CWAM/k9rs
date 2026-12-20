# ADR-0003: ratatui + crossterm + tokio, TEA action loop, virtualised table

- Status: Proposed
- Date: 2026-12-20

## Context

k9s is built on forks of tview and tcell, with UI and model logic interleaved, 49 `QueueUpdateDraw` call
sites, and no screen-level tests. Terminal robustness bugs recur: a 100% CPU hang after an edit with a resize
(#4425), freezes (#4240), truecolor lost under tmux (#4285), and pasted text triggering a scale (#4292).

## Decision

- **ratatui 0.30** (pinned `~0.30`) with the **crossterm 0.29** backend, behind a thin `Tui` wrapper
  (the ratatui template pattern), so swapping the backend stays cheap.
- **The Elm architecture (TEA):** every change goes through one `Action` enum. Terminal events go through a
  keymap trie to become `Action`s. Background tasks send `Action`s. Components implement `handle_event`,
  `update` and `draw`. Rendering is driven by a dirty flag with an FPS cap. The render task never awaits I/O.
- **Async:** `tokio::select!` over crossterm `EventStream`, the action channel, and the tick and render intervals.
  Expensive recomputes (sort, filter, tree build) use gitui's latest-wins job pattern on `spawn_blocking`.
- **Virtualised table:** a custom `StatefulWidget` that builds cells only for
  `[offset, offset + height]`. Column widths are recomputed on data change, not per frame.
- **Mouse:** a per-frame hit-map of `(Rect, Target)`, with mouse capture that can be toggled so native text selection still works.
- **Bracketed paste on.** Pasted text goes only to an input that has focus, never to action keys.
- **Terminal capabilities:** detect truecolor (`COLORTERM`, tmux passthrough), fall back to 256 colours, then 16.
  Opt-in Kitty keyboard protocol.
- **Testing:** every component gets `TestBackend` + `insta` snapshots. A PTY-level end-to-end test (`portable-pty` + `vt100`)
  drives the real binary.

## Consequences

- No forked UI libraries. ratatui 0.31 will need one migration.
- TEA makes the UI deterministic and replayable: an `Action` log can reproduce bug reports.
- A custom table widget is ours to maintain, roughly 500–800 lines.

## Alternatives considered

- **cursive** (retained-mode): less control over rendering performance, and a smaller ecosystem.
- **termwiz backend:** richer features, but fewer examples. ratatui's modular backends keep it open.
- **Thread-and-channel design (kubetui):** works, but tokio everywhere is simpler alongside kube-rs.
