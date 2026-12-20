# ADR-0005: Read k9s config formats, own state separately

- Status: Proposed
- Date: 2026-12-20

## Context

k9s users have invested in `config.yaml`, per-context config, `aliases.yaml`, `hotkeys.yaml`, `views.yaml`,
`plugins.yaml` (50+ community plugins), `jumps.yaml`, and 44 skins. All of them have JSON Schemas in
`internal/config/json/schemas/`. k9s also writes runtime state (the active namespace and view) into the same
config files (#1195), and it only logs validation errors.

## Decision

- **Read** k9s files from `$K9S_CONFIG_DIR`, or from the same platform paths k9s resolves through `adrg/xdg`
  (`$XDG_CONFIG_HOME/k9s` when set; otherwise `~/.config/k9s` on Linux, `~/Library/Application Support/k9s` on macOS,
  `%LOCALAPPDATA%\k9s` on Windows), as the lowest-priority layer. A unit test pins this lookup order per OS.
- **k9rs's own config** lives in `$XDG_CONFIG_HOME/k9rs/` and overrides k9s values. It uses the same file names and
  schemas, plus k9rs-only keys under a `k9rs:` section. `k9rs config import` copies k9s files in once.
- **State is not config:** active namespace and view, history, pinned contexts and saved forwards go in
  `$XDG_STATE_HOME/k9rs/state.yaml`. k9rs never writes to k9s files.
- **Validation:** serde types generate JSON Schemas (`schemars`), committed to `schema/` for editor
  autocompletion. Errors appear in the UI with file, line and column (`miette`). An invalid file is skipped
  with a visible warning. An invalid file never causes a panic (#4321, #4319).
- **Exact semantics:** `views.yaml` keys match the full GVR exactly, not by prefix (#4465).
  Plugin shortcuts that clash with built-in keys are reported (#4234).
- **Compatibility tests:** run the loaders against k9s's own `testdata/` and the bundled skins and plugins,
  pinned to a k9s version per k9rs release.

## Consequences

- Moving from k9s takes no effort, and both tools can be used side by side.
- k9rs carries some k9s format quirks forever. New capabilities go in k9rs-only keys.

## Alternatives considered

- **A new config format only (TOML):** cleaner, but it throws away users' investment and the plugin ecosystem.
- **Write to k9s files:** risks corrupting the config of a tool the user still runs.
