# Backlog

Open items collected from the build agents' reports through wave 7, checked against the code on 2026-12-22 (reports `verify-a/b/c`).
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
- **`d` is not a describe:** it shows the YAML plus an events list (`controller.rs` `detail_text`). Build a kubectl-style describe (per-kind sections, generic fallback).
- **Command grammar:** `/filter` swallows the rest of the line, so `:pod ns /re -l app=x @ctx` ignores the selector and context; `:help` shows that order.
- **Command aliases:** a k9s alias with arguments, or an alias of an alias, gives "unknown resource" (`controller.rs` alias resolution).
- **PF column** on pods is always empty (`fn: port_forward` returns Missing; no overlay).
- **k9s config silently ignored** (parsed, never read, no warning): per-context `proxy.address`; views `sortColumn`; `noExitOnCtrlC`; `thresholds`; `screenDumpDir` (log save path, #343); `apiServerTimeout`; `maxConnRetry`; `liveViewAutoRefresh`; `logger.columnLock`, `logger.logBufferSize`; `ui.crumbsless`, `splashless`, `noIcons`, `reactive`, `logo`, `invert`, `defaultsToFullScreen`, `useFullGVRTitle`; `gpuVendors`; `skipLatestRevCheck`; `disablePodCounting`; context `logo` and `view.active` (last view not restored). `CliOverrides.{skin,crumbsless,fps,keymap}` have no CLI flag. Wire each or warn that it is not supported.
- **OIDC:** kube is built without `oidc`, so `auth-provider: oidc` tokens are never refreshed (exec plugins such as kubelogin are fine).
- **Missing k9s keys:** `?` help, `ctrl-a` aliases, `-` last command, `ctrl-s` save table, `ctrl-z`/`ctrl-e`/`ctrl-g` toggles; mouse double-click (#4377). No `--keymap` flag; no emacs preset though principle 1 promises one.
- **Command palette** offers only history, aliases, pf, help and quit; tab completion lacks `create`, `apply`, `cp`.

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
- **XRay:** actions on tree nodes (Enter opens YAML only), ephemeral/claim-template PVC links, and children that are themselves custom resources (never watched).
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
- **Theme:** the skin's `title_counter` and `title_filter` styles are never drawn; detail and prompt views use no border/title styles.
- **Roadmap gaps not listed elsewhere:**
  - secrets and other descriptor kinds use full watches (no `metadata_watcher`, #4248); RBAC changes are not watched; the reflector does not coalesce queued upserts for lagging subscribers;
  - no column picker; config files not re-checked while running, no miette snippet in the UI; RBAC-denied actions are refused when pressed, not greyed out;
  - workload port-forward not offered; no label/regex multi-pod log selection; no `jaq` expressions in JSON logs;
  - no tabs or split panes; no pinned contexts; no ephemeral-storage or GPU columns;
  - diff: no managed-field owner gutter, not live; no `kubectl explain` browser;
  - per-context alias and plugin files not read; jump templates support only field and `index`;
  - per-cluster skin by regex (#1487), system 16-colour theme (#1234), tmux truecolor detection (#4285);
  - Phase 0: CI scale benchmark, syntect asset dump, wiremock testkit variant;
  - `k9rs-mcp`: MCP resources and HTTP transport.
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
  - optional AI assistant panel;
  - cluster discovery through `aws`/`az`/`gcloud`, update check (#657).

## Redundancy (ADR-0008)

See `docs/redundancy-report.md`. Open owners to decide:

- Event time is computed twice and has drifted: `k9rs-kube/src/fetch.rs` and `k9rs-resources/src/funcs/misc.rs` (`event_last_seen` lacks `firstTimestamp`). Suggested owner: `k9rs-core`.
- `~` / kubeconfig path expansion three times: `k9rs-kube/src/kubeconfig.rs`, `k9rs-config/src/import.rs`, `k9rs/src/cp.rs` (`expand_home`).
- `pod_is_ready` stays in `portforward.rs` (moving it would add a kube→resources edge).
- Unused public functions: `ViewStack::pop_to_root`, `LogView::with_keymap`, `set_picker_hint`, `is_json_pretty`, `TableView::set_title`, `ReflectorManager::is_cluster_wide_forbidden`, `Views::get_exact`/`split_view_key`, `resolve_kubeconfigs`, `parse_config`, `OwnerGraph::orphans`, `watchable`, `with_string_overrides`, `env_key`, the `light` theme. Wire or delete.
- Smaller duplicates: smart-case search (`k9rs-tui/src/search.rs` vs `k9rs-filter`), type-meta fill-in (`k9rs-mcp/src/cluster.rs` `stamp` vs `k9rs/src/diff_view.rs`), `(namespace, name)` identity (`k9rs/src/multi.rs` `key_of` vs `k9rs-kube/src/util.rs`), temp-file-then-rename (`k9rs-config` state and kubectl, `k9rs-kube` discovery), `to_yaml` (`k9rs-helm` vs `k9rs-resources`), `str_at` (`k9rs/src/logs.rs` vs `drill.rs`), pod read-only/Running check (`k9rs/src/debug.rs` vs `shell.rs`, the one jscpd clone; `redundancy-report.md` names the wrong one).
- Stale comments: `k9rs/src/helm_view.rs:7-8` (owner=helm selector is used), `k9rs-resources/src/funcs/common.rs:25`, `k9rs/src/controller.rs:53`.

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
- **Doc and packaging fixes:** PUBLISHING.md section 7 mentions a `cargoHash` the flake does not have (it uses `cargoLock.lockFile`); RELEASING.md tries `cargo binstall` before the crates.io publish; the AUR PKGBUILD installs no licence file; no `.dockerignore` (`COPY . .` sends `target/`); Dockerfile and flake comments about aws-lc-sys are stale (it is not in Cargo.lock).
- **README:** says 29 built-in kinds (46), links `#status-as-of-2026-12-21`, and overstates the k9s settings used. KEYBINDINGS lacks `:pulses`, `:capacity`, the pulses panel keys, Helm `y`/`d` and the log source-list keys.

## Test and infrastructure

- **Never run against a real cluster:** the kind e2e (`cargo xtask e2e`), the KWOK bench (`cargo xtask bench`), and the macOS and Windows CI matrix. The first real runs are the maintainer's. The vendored metrics-server manifest (v0.7.2) was written from memory; verify it.
- **e2e RBAC test will fail:** `k9rs-e2e/tests/rbac.rs` expects `Reconnecting`, but a 403 now gives `ConnState::Failed("forbidden: …")`. Fix the assertion and the module doc.
- **fakeapi:** no controllers (deleted pods aren't recreated); list paging only without selectors; a watch never sends DELETED when an object stops matching its selector.
- **`scale.rs` regression guard** (`k9rs-e2e/tests/scale.rs:60`) is not run by CI or xtask.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
