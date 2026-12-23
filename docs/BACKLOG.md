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

- **Partial first screen ignores the sort:** on the first load of a list over 4 000 rows sorted by something other than name (newest first, say), the 500-row partial screen holds the first 500 by name; the order jumps when the full list arrives and the cursor follows its object.
- **Memory at 50k pods:** about 24 KiB per pod, and not reduced yet. Objects as `serde_json::Value` are about 11 KiB of it (12 times their JSON); store them compactly and parse on demand.
- **Row size** (about 2.6 KiB): share the `Gvr` of `ObjectKey` and avoid copying labels.
- **Filter latency at 50k pods:** mean 91 ms against a 100 ms limit, one run of three over. Filtering runs in the background above 20k rows (`INTERACTIVE_THRESHOLD`); measure what that costs and tune.
- **Scrolling** sits at the 30.3 FPS redraw cap; shorten the render interval for headroom.
- **Metrics polls:** 0.3–0.5 s of one core per poll at 50k pods (about 9 % idle CPU).
- **Mixed-kind views** still re-render every row on any change.
- **100k pods** not measured: the fake server has no lower-memory mode (generate pods lazily). Measure on real hardware with `cargo xtask bench` (KWOK) and fill in the k9s column.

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
