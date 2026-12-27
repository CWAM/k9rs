# ADR-0005: First-run import of k9s config and kubeconfig discovery

- Status: Accepted (2026-12-21)
- Date: 2026-12-20, revised 2026-12-21

## Context

k9s users have invested in `config.yaml`, per-context config, `aliases.yaml`, `hotkeys.yaml`, `views.yaml`,
`plugins.yaml` (50+ community plugins), `jumps.yaml`, and 44 skins. All of them have JSON Schemas in
`internal/config/json/schemas/`. k9s also writes runtime state (the active namespace and view) into the same
config files (#1195), and it only logs validation errors.

Maintainer direction (2026-12-21): on first run, k9rs should search for existing k9s config and kubeconfig
files and copy the relevant data into its own config.

## Decision

### First run: discover, preview, import

When no k9rs config exists (or on `k9rs config import`), k9rs scans for:

| Source | Where it looks |
|---|---|
| k9s config | `$K9S_CONFIG_DIR`, then the paths k9s resolves through `adrg/xdg`: `$XDG_CONFIG_HOME/k9s` when set, otherwise `~/.config/k9s` (Linux), `~/Library/Application Support/k9s` (macOS) or `%LOCALAPPDATA%\k9s` (Windows). Also the legacy `~/.k9s` from older k9s releases |
| k9s state | Per-context dirs under the k9s data dir (`clusters/<cluster>/<context>/config.yaml`): favourite namespaces, last view |
| kubeconfigs | Every path in `$KUBECONFIG`, `~/.kube/config`, and `*.yaml`, `*.yml` and `config*` files directly in `~/.kube/` that parse as `kind: Config` |

The scan results are shown on a one-screen **import preview** listing what was found, with checkboxes. Nothing is
written until the user confirms. Headless use: `k9rs config import --yes` or `--no-import`.

### What gets copied, and what doesn't

- **Copied** into `$XDG_CONFIG_HOME/k9rs/` (macOS: `~/Library/Application Support/k9rs`):
  - settings from k9s `config.yaml`, mapped to k9rs keys
  - skins, aliases, hotkeys, `views.yaml`, `plugins.yaml` and `jumps.yaml`
  - per-context preferences
- **Referenced, not copied: kubeconfigs.** k9rs records the discovered kubeconfig paths in its own config
  (`kubeconfigs: [~/.kube/config, ~/.kube/*.yaml]`) and loads them live. It never stores a copy of the
  credentials, for three reasons:
  - Tokens and certificates rotate, and cloud CLIs (`aws`, `gcloud`, `az`) rewrite kubeconfigs, so a copy goes stale.
  - A second copy of cluster credentials is a second thing to leak.
  - `kubectl` and k9rs must agree on what a context is.
  Context names, the current-context choice, and per-context k9rs settings are what k9rs keeps.
- An `import.lock` records each source path, its content hash and the k9s version.
  `k9rs config import --update` shows a diff of what changed in k9s since the last import and lets the user apply it.

### After import

- k9rs **never writes to k9s files**, and to a kubeconfig only when asked: switching context inside k9rs
  doesn't change kubectl's `current-context` unless the user enables it (`sync_kubectl_context: true`), and
  `r` in `:ctx` renames a context after a confirmation that names the file.
- **State is not config:** active namespace and view, history, pinned contexts and saved forwards go in
  `$XDG_STATE_HOME/k9rs/state.yaml`.
- **Validation:** serde types generate JSON Schemas (`schemars`), committed to `schema/` for editor
  autocompletion. Errors appear in the UI with file, line and column (`miette`). An invalid file is skipped
  with a visible warning and never causes a panic (#4321, #4319). An import that fails for one file still imports the rest.
- **Exact semantics** carried over from k9s formats: `views.yaml` keys match the full GVR exactly, not by
  prefix (#4465). Plugin shortcuts that clash with built-in keys are reported (#4234).
- **Compatibility tests:** run the importer against k9s's own `testdata/` and the bundled skins and plugins,
  pinned to a k9s version per k9rs release.
- The 44 k9s skins can be bundled as built-in themes. They are Apache-2.0, so they would live in
  `third_party/k9s-skins/` with k9s's `LICENSE` beside them ([ADR-0009](0009-license.md)).

### Revision 2026-12-26: kubeconfigs follow kubectl

- `$KUBECONFIG`, when set, wins over the `k9rs.kubeconfigs` list (only `--kubeconfig` wins over it).
  A list written once must not decide which cluster a later `export KUBECONFIG=…` talks to.
- Kubeconfigs are not ticked in the preview. Ticked ones are recorded with `~/.kube/config` first and
  `$KUBECONFIG` files last.
- The first run shows the preview only when there is k9s config to import, and a skip is recorded in
  `config.yaml`.
- `--update` applies only sources that are new or whose hash differs from `import.lock`; replaced files
  are copied to `<name>.bak`.

## Consequences

- Moving from k9s is one confirmation screen. k9rs is then independent, so later k9s upgrades can't break it.
- The two configs can drift apart. `import --update` makes re-syncing an explicit choice.
- The importer must understand every k9s format version still in use. The pinned compatibility tests cover this.

## Alternatives considered

- **Read k9s files live on every start** (the earlier draft of this ADR): no copy, but every k9s format change
  becomes a k9rs bug, and k9rs-only settings have no clean home.
- **Copy kubeconfig contents:** rejected for the staleness and secret-duplication reasons above.
- **A new config format only (TOML), no import:** cleaner, but it throws away users' investment and the plugin ecosystem.
