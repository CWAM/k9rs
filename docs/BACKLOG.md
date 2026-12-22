# Backlog

Open items collected from the build agents' reports through wave 6 (2026-12-22).
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Bugs and unreachable features

- **Set image is unreachable.** `i` does nothing: no descriptor in `crates/k9rs-resources/descriptors/builtin.yaml` has the `set_image` capability.
- **Rollback on ReplicaSets is unreachable.** The action lists ReplicaSets, but their descriptor lacks the `rollback` capability.
- **Config read but not applied:** `hotkeys.yaml`, `jumps.yaml`, `k9rs.keymap`, `k9rs.fps`, `k9rs.sync_kubectl_context`.
- **Flags accepted but no effect:** `--refresh` (the app is watch-driven; remove or repurpose), `k9rs config import --update` (should show a diff via `diff_since_lock`).
- **Namespace persistence:** the controller's `persisted_namespace`/`persist_namespace` should use `StateFile::context` and `StateFile::update` (names with `:` or `/`, and write safety).
- **Logs:**
  - Workload logs with no pods stay at "connecting" instead of saying no pods match.
  - Scrolling with hidden (filtered) lines steps over invisible entries.
  - `FilterSpec::matches` ignores labels, so `app=web` in a log view matches every line.
- **Plugins:**
  - An `override: true` plugin on a key the table itself binds (sort, movement) never fires (now also `shift-o`, `shift-left`, `shift-right`).
  - User hotkeys don't override action keys.
- **Exec:**
  - On Windows the stdin reader thread swallows the first key after a session.
  - A node-shell pod is left behind if k9rs is killed mid-session.
  - Restored forwards show an empty CONTAINER column.
- **Multi-namespace views:**
  - The RBAC badge and pod metrics ask cluster-wide, which is wrong for namespace-only users.
  - Helm, xray, diff and pulses ignore the namespace selection.
- **Palette:** opening it can block the controller for up to 2 s while it lists namespaces.

## Performance (see `docs/performance.md`)

- **First rows at 50k pods:** 1.67 s against a 1 s target. Rendering 50k rows takes about 1.1 s, which is most of it.
- **Metrics polls:** each poll re-renders every row (about 1 s of one core) while holding the view's object lock, causing ~16 % idle CPU.
- **Background results:** give each `TableView` `.with_wake(..)` sending `Action::Render`, so background results don't wait for the next tick. Then the inline-filter threshold (150k rows) can come down.
- **`CellValue::sort_cmp`** allocates two `to_lowercase()` strings per text comparison. Fix it in core so `row_index.rs` can drop its own ordering copy (ADR-0008).
- **Fewer copies:**
  - Consider `Delta::{Reset,Upsert}(Vec<Arc<Row>>)` to stop cloning rows.
  - `RowStore` has no users outside core.
  - Multi-namespace views and the nodes view's pod watch still copy objects.
- **100k pods** OOM'd in the sandbox (the fake server alone used 3.9 GB). Measure on real hardware with `cargo xtask bench` (KWOK) and fill in the k9s column.

## Not yet built

- **Mixed-kind views:** mutating actions, metrics, and an incremental (not full) re-render.
- **History:** YAML, describe, log and Helm sub-page views aren't recorded. Hide-completed resets per view.
- **Helm:**
  - the ConfigMap storage driver;
  - subchart and `global` values merge for "all values";
  - a live-refreshing diff view.
- **Cross-context `:diff`:** connect without blocking the controller.
- **XRay:** actions on tree nodes, ephemeral/claim-template PVC links, and children of custom resources.
- **Port-forward:** annotation auto-forwards (`k9scli.io/auto-port-forwards`); service, workload, restore and resize paths are untested in the app.
- **Logs:**
  - pod-table CPU sparklines (`k9rs.sparklines`);
  - persisted pipe history;
  - a test for the interactive pipe mode;
  - a PTY test for the `P` source list.
- **Pulses:** the pods tile should open a phase-filtered list.
- **Debug containers:** `k9rs.debug.image` is read straight from `config.yaml` (the loader warns about an unknown field until `K9rsSection` has it); no node debug.
- **File copy:** symlinks are skipped; uploads can leave a partial file if cancelled; no real-cluster test of `tar` variants (GNU, busybox).
- **Create/apply:** `ctrl-n` runs discovery again on each use; no fallback-table (no descriptor) key.
- **Drain:** a cancel handle.
- **Editor:** keep the draft on a cancelled or rejected edit.
- **Plugins:** warn about `bash -c` plugins that substitute `$INPUT_*` unescaped.
- **Theme:** DetailView, chrome and prompt don't use all theme styles (`border*`, `title*`, `dialog*`).
- **Phase 1 leftovers:**
  - limited-RBAC fallback for mixed views, xray, Helm, pulses and metrics;
  - a per-row event marker column;
  - a `k9rs.allowReadOnlyOverride` setting (today only `K9RS_ALLOW_READONLY_OVERRIDE=1`);
  - Ctrl-C at a credential prompt ends k9rs instead of cancelling the plugin;
  - a kubeconfig file created in a directory that did not exist at startup is not noticed.
- **Phase 4 (ROADMAP):**
  - merged multi-cluster views;
  - GitOps status;
  - security report CRDs;
  - event retention;
  - JSON-RPC plugins;
  - optional AI assistant panel.

## Redundancy (ADR-0008)

See `docs/redundancy-report.md`. Open owners to decide:

- `event_time` is still in `k9rs_resources::funcs` and `k9rs_kube::fetch` (suggested owner: `k9rs-core`).
- Kubeconfig path expansion overlaps between `k9rs-kube` and `k9rs-config`.
- `pod_is_ready` stays in `portforward.rs` (moving it would add a kube→resources edge).
- Unused TUI setters.

## Release readiness

- **Unfilled placeholders:**
  - the Homebrew tap repo `k9rs/homebrew-tap` and the `HOMEBREW_TAP_TOKEN` secret;
  - the Nix `fakeHash`;
  - AUR `SKIP` sums;
  - winget `InstallerSha256`.
  See `docs/RELEASING.md`.
- **Can't publish to crates.io yet:**
  - `k9rs-kube`, `k9rs-tui` and `k9rs-mcp` have versioned dev-dependencies on unpublished crates (`k9rs-testkit`, `k9rs-fakeapi`), which must become path-only;
  - `k9rs-testkit` needs `publish = false`.
- **`k9rs-mcp` is in the release:** cargo-dist builds and releases it alongside `k9rs`, with its own archives and Homebrew formula. Decide whether to keep that, or set `[package.metadata.dist] dist = false`.
- **Unverified:**
  - the musl builds, which need `rustup target add`, blocked in the sandbox (and the ring/aws-lc-sys C builds under musl are a risk);
  - Docker, Nix, makepkg, winget, `cargo binstall`;
  - the CI `packaging` job's `cargo-dist@0.34.0` install.
- **No `cliff.toml` yet:** changelog generation uses git-cliff defaults.

## Test and infrastructure

- **Never run against a real cluster:** the kind e2e (`cargo xtask e2e`), the KWOK bench (`cargo xtask bench`), and the macOS and Windows CI matrix. The first real runs are the maintainer's. The vendored metrics-server manifest (v0.7.2) was written from memory; verify it.
- **e2e RBAC test:** should assert a distinct Forbidden connection state; the reflector reports `Failed("forbidden: …")` now.
- **fakeapi:** no controllers (deleted pods aren't recreated), no list paging, label-selector changes don't emit watch events.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
