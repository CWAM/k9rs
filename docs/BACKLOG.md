# Backlog

Open items collected from the build agents' reports through wave 6 (2026-12-22).
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Bugs and unreachable features

- **Exec:**
  - On Windows the stdin reader thread swallows the first key after a session.
  - A node-shell pod is left behind if k9rs is killed mid-session.
  - Restored forwards show an empty CONTAINER column.
- **Multi-namespace views:** `:diff` takes its namespaces from the command, not the selection; `:capacity` is cluster-wide.
- **Custom jumps:** kinds without a built-in descriptor are matched on object metadata only, and an API server field selector is not sent.
- **Remapping built-in keys:** only plugins and hot keys with `override: true` can take a built-in key; there is no `keymap.yaml` to move a built-in action to another key.
- **Hot keys:** the k9s per-context `hotkeys.yaml` is not read, and hot keys are not listed in the footer.
- **Logs:** "no pods match" is checked when the view opens; pods that all disappear later are not announced.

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

- **Repository home:** every URL says `github.com/k9rs/k9rs`; pick the real owner first ([PUBLISHING.md](PUBLISHING.md) section 0).
- **Unfilled placeholders:**
  - the Homebrew tap repo `k9rs/homebrew-tap` and the `HOMEBREW_TAP_TOKEN` secret;
  - the Nix `fakeHash`;
  - AUR `SKIP` sums;
  - winget `InstallerSha256`.
  The one-off setup for each is in [PUBLISHING.md](PUBLISHING.md).
- **crates.io:** ready. `cargo publish --workspace --dry-run` passes (test crates are path-only dev-dependencies, `k9rs-testkit` has `publish = false`).
- **`k9rs-mcp` ships in the release** with its own archives and Homebrew formula (decided 2026-12-23).
- **Trusted Publishing for crates.io** (no stored token): needs a publish job in CI after the first manual publish.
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
