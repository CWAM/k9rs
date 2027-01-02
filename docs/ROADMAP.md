# k9rs Roadmap

_Last updated: 2026-12-27 · Status: proposal, open for review (licence, config import and Kubernetes versions decided)_

k9rs is a ground-up Rust rewrite of [k9s](https://github.com/derailed/k9s).
The aim is to be the best Kubernetes tool around: k9s's speed and keyboard flow,
plus the features k9s users have asked for for years and the best of Lens,
in a smaller, faster and better-tested codebase.

This roadmap is built on four research documents in [`research/`](research/):

| Doc | Used for |
|---|---|
| [k9s-architecture.md](research/k9s-architecture.md) | What k9s does, how it's built, and which of its code to leave behind |
| [feature-requests.md](research/feature-requests.md) | What users ask for, ranked by 👍, plus the bugs that reveal design flaws |
| [lens-and-competitors.md](research/lens-and-competitors.md) | Lens, Freelens, Headlamp, kdash, kubetui, Aptakube, Radar and krew plugins |
| [rust-ecosystem.md](research/rust-ecosystem.md) | Crate choices (versions verified 2026-12-20) and patterns from ripgrep, bat, gitui and helix |

Key decisions are recorded as ADRs in [`adr/`](adr/).

---

## Current status

_As of 2026-12-27 (main `77a8baa`). CI and release facts updated 2027-01-02._

Every Phase 0–3 feature in this roadmap is built and wired into the app, and Phase 4 has
the `k9rs-mcp` server; the rest of Phase 4 is deliberately not started. The code has
been through a line-by-line verification of the backlog, a test-suite audit
([test-audit.md](test-audit.md): 1,095 → about 810 tests, 90.4 % line coverage) and a
four-part final audit (security, correctness, docs/UX/release, architecture) whose
findings are fixed or listed in [BACKLOG.md](BACKLOG.md).

v0.1.0 was released on GitHub and the Homebrew tap on 2026-12-30. CI runs on Linux,
macOS and Windows, and the kind end-to-end suite passes there. What has **not** happened,
so **no phase exit criterion is formally met yet**:

- the tests have not run on Windows: on 2026-12-30 that CI job failed at clippy, before
  the test step (the Windows release binary builds);
- crates.io, winget and AUR are manual publishing steps and are not verified here
  ([PUBLISHING.md](PUBLISHING.md));
- the KWOK scale benchmark has run only once, at 2,000 pods, to check the harness;
- the comparison with k9s (and sofka) has been measured only on KWOK, on one macOS
  laptop ([benchmark.md](benchmark.md)), not on a real cluster.

An unticked box below is unticked for one of those reasons or for a gap named in its
*Partial* note; a ticked box means the item works in the app against the fake API.

- **Phase 0:** done except the KWOK benchmark run and a green Windows CI job.
- **Phase 1:** built. At 50k pods against the fake API: first rows 43 ms after sync,
  462 MiB RSS loaded (350 MiB at the end of the run), about 60 FPS scrolling, filter 59 ms mean;
  at 100k: 830 MiB loaded, filter 130 ms mean. Not verified on KWOK or against k9s
  ([performance.md](performance.md)).
- **Phase 2:** built, including keymap.yaml with k9s/vim/emacs presets, every k9s setting
  wired or reported, read-only and typed confirmations everywhere, native exec/edit/port-forward
  (edit sends a merge patch, like `kubectl edit`). The release
  configuration is verified by v0.1.0; the Docker, Nix, AUR and winget recipes are not.
- **Phase 3:** built: logs v2 (JSON, jaq, pipe, label/regex selection), history, command
  palette, tabs and split panes, multi-namespace and mixed-kind views, explain browser,
  pulses, capacity, xray, live diffs, Helm, debug containers, node shell and debug, file
  copy, create/apply, pinned contexts, column picker.
- **Phase 4:** the `k9rs-mcp` server (stdio and Streamable HTTP, resources, read-only by
  default). The other Phase 4 items are not started.

## 1. Why a rewrite, not a port

k9s is about 50.6k lines of Go in `internal/`, and much of it repeats itself:

| k9s today | Effect | k9rs answer |
|---|---|---|
| 41 of 50 `render/*.go` files repeat the same Header/Render/`specs.realize` boilerplate | Every new kind means a new file; behaviour drifts | **One descriptor-driven resource engine** ([ADR-0002](adr/0002-descriptor-driven-resources.md)) |
| 4 hand-maintained GVR registries (`model/registry.go`, `dao/accessor.go`, `view/registrar.go`, `dao/registry.go`) | Adding a kind touches 3–4 files | One registry, built at startup from discovery plus built-in descriptors |
| Extender decorator chains (`NewPortForwardExtender(NewVulnerabilityExtender(NewRestartExtender(…))))`) and `logOptions` copied into 6 views | Copy-paste views | **Actions as data**: capability table plus key map |
| Pod status computed twice (`render/pod.go:465` and `:569`) | Table and sanitize can disagree | One `pod_status()` used by table, health, pulses and xray |
| Poll-over-cache: re-list and re-render **every row every 2 s**; generic kinds and CRDs re-list from the API server every tick | Slow above ~5–10k rows (#1462); API load (#1715, #4375, #4248) | **Watch-driven incremental updates** with a virtualised table ([ADR-0001](adr/0001-watch-driven-data-plane.md)) |
| Shells out to `kubectl` for edit, shell, attach and dir (10 call sites) | Hidden runtime dependency, untestable | **Native exec, attach and edit** through kube-rs ([ADR-0004](adr/0004-native-operations.md)) |
| Embedded grype and syft (`go.mod` is ~430 lines) | Heavy build and binary | Optional feature or external process ([ADR-0007](adr/0007-optional-heavy-features.md)) |
| Global mutable registries, back-edges between packages, 16 `BOZO`s | Races on context switch, hard to test | Layered crates with no back-edges; `ClusterSession` per context |
| No end-to-end tests, no screen snapshots, `dao` under-tested (19 of 49 files) | Regressions in logs, exec and port-forward | Snapshot tests for screens, a fake API server, and kind/KWOK end-to-end runs in CI |

A line-by-line port would carry all of this over. The plan instead keeps
**k9s's UX and config formats** and rebuilds the internals.

---

## 2. Principles

1. **Keyboard-first, k9s-familiar.** Default keys match k9s. A `--keymap vim|k9s|emacs` preset and full remapping are first-class (#625, #1318).
2. **Fast at any cluster size.** Watch, don't poll. Format only the rows on screen. Sort and filter off the render thread. Re-render only what changed.
3. **Data over code.** Columns, actions, aliases, jumps and themes are declarative. Rust code is only for truly computed values such as pod status or CPU %.
4. **Safe by default.** Destructive actions are RBAC-aware, read-only mode is enforced everywhere, and high-blast-radius deletes need the resource name typed to confirm (#319, #2819, #4478, #4292).
5. **Honest errors.** A status bar and error pane replace "check the log file". k9rs starts in a degraded mode with limited RBAC instead of panicking (#2465, #724).
6. **Drop-in for k9s users.** On first run, k9rs finds your k9s config and kubeconfigs, shows what it found, and imports k9s settings, skins, aliases, hotkeys, views, plugins and jumps into its own config. Kubeconfigs are referenced in place, never copied ([ADR-0005](adr/0005-k9s-config-compatibility.md)).
7. **No redundant code, enforced by tooling.** See §6.
8. **Single static binary with no runtime dependencies.** `kubectl` is only an optional fallback.

---

## 3. Architecture at a glance

```
                ┌──────────────────────── k9rs (bin) ────────────────────────┐
                │ clap CLI · panic hook (restores terminal) · tracing init   │
                └──────────────┬─────────────────────────────────────────────┘
                               ▼
  k9rs-tui ── ratatui + crossterm · TEA loop (Action enum) · view stack · keymap trie
     │         virtualised table · syntect YAML/JSON · charts · mouse hit-map
     ▼
  k9rs-resources ── descriptors per GVK (columns, health, sort keys, capabilities)
     │              computed fns (pod_status, node_roles, ready, cpu%)
     │              generic fallback = server-side Table columns
     ├── k9rs-filter ── regex smart-case · inverse · label selector · nucleo fuzzy · jq (opt)
     ├── k9rs-config ── k9s-compatible loaders · layering · schemars JSON Schemas · miette errors
     ├── k9rs-plugin ── k9s shell plugins · $VAR expansion · (later) JSON-RPC host
     ▼
  k9rs-kube ── ClusterSession · kubeconfig (multi-file) · discovery + aliases
     │          ReflectorManager (one watch per GVK+scope, shared, metadata-only when possible)
     │          logs · exec/attach · port-forward · metrics.k8s.io · RBAC can-i cache
     ▼
  k9rs-core ── Gvr ids · Row/Column/Delta model · Quantity · Action/Event enums · jobs
                (no I/O, no UI)

  k9rs-testkit ── fake API server · fixtures · TestBackend + insta helpers · kind/KWOK harness
```

Dependencies only point downward. `k9rs-kube` has no UI dependencies, so it can
also power headless modes (`k9rs --check`, `--snapshot` and `info`,
[ADR-0015](adr/0015-headless-output-and-exit-codes.md)) and the MCP server. The rule of thumb, borrowed from ripgrep, is to split a crate
off only when it has a clean API and a second consumer. `filter` and `plugin`
qualify. Highlighting stays inside `tui` until something else needs it.

**Core stack** (versions as of 2026-12-20, see the
[dependency shortlist](research/rust-ecosystem.md#9-dependency-shortlist-all-versions-verified-on-cratesio-2026-12-20-unless-noted)):

| Area | Choice |
|---|---|
| Kubernetes client | `kube` / `kube-runtime` 5.3, `k8s-openapi` 0.29, `rustls-tls` |
| Terminal UI | `ratatui` 0.30 (pinned `~0.30`; 0.31 has breaking changes pending), `crossterm` 0.29 |
| Async runtime | `tokio` |
| Filtering | `regex`, `nucleo` |
| Highlighting and diffs | `syntect` (pure-Rust engine, small embedded dump, bat-style), `similar` |
| Config and YAML | `serde-saphyr` (`serde_yaml` is deprecated), `schemars` |
| CLI, errors, logs | `clap`, `thiserror` + `color-eyre`, `tracing` |
| Testing | `insta` + `TestBackend`, `cargo-nextest` |
| Release | `cargo-dist` |

MSRV follows kube (currently 1.95). Edition 2024. Supported Kubernetes follows kube-rs: the latest minor and the 5 below it, currently **1.32–1.37** ([ADR-0010](adr/0010-kubernetes-version-support.md)). Licence: **Unlicense OR MIT**, as ripgrep ([ADR-0009](adr/0009-license.md)).

---

## 4. Phases

Version numbers are targets, not dates. Each phase ends with exit criteria that
can be measured. Issue numbers refer to `derailed/k9s`.

### Phase 0 — Foundations (`v0.0.x`, internal)

Goal: a workspace where it is easier to do the right thing than to cut corners.

- [x] Licence files (`UNLICENSE`, `LICENSE-MIT`, `COPYING`).
- [x] Cargo workspace with the crates above, shared `[workspace.dependencies]`, workspace `[lints]` (`clippy::pedantic` warn, `unsafe_code = "forbid"`), edition 2024. MSRV is set via `rust-version = "1.95"`; no `rust-toolchain.toml` pin (it would force a toolchain download). `k9rs-jobs` and `k9rs-highlight` are not created yet.
- [x] CI (GitHub Actions) on Linux, macOS and Windows (the Windows job has not passed yet):
  - fmt, clippy `-D warnings`, nextest, doc tests
  - `cargo-deny` (licences and advisories), `cargo-machete` (unused dependencies)
  - MSRV check and the duplication gate (§6)
- [x] `k9rs-testkit`: a fake API server (kube `Client` over `tower-test`) plus a `TestBackend` → `insta` snapshot helper.
  - *Note:* a `wiremock` variant was planned and dropped: no test needs it. `tower-test` scripts single requests and `k9rs-fakeapi` already serves real HTTP, watches and upgrades included.
- [ ] A kind cluster in CI for end-to-end smoke tests, and a KWOK cluster with **50k fake pods** as the scale benchmark.
  - *Partial:* `cargo xtask e2e` (run by the CI `e2e` job), `cargo xtask bench` (KWOK) and `cargo xtask bench --fake` exist. CI guards performance at 20k pods against the fake API (the `scale` job). Fake-API results at 50k pods are in [performance.md](performance.md). Both CI jobs passed on 2026-12-30. KWOK has not been run yet.
- [x] `xtask`: generate JSON Schemas (bottom pattern), shell completions, man pages and the syntect asset dump (bat pattern).
  - *Note:* `ci`, `schema`, `e2e`, `bench`, `demo`, `completions` (bash, zsh, fish, PowerShell, elvish) and `man`; `completions` and `man` write to `target/dist-assets/` and are release assets. No dump step was needed: k9rs uses syntect's bundled binary pack (`SyntaxSet::load_defaults_newlines`), loaded on the first detail view, not at startup (about 1 ms to load and 6 ms for the first YAML line in a release build).
- [x] `docs/ARCHITECTURE.md` and a `CONTRIBUTING.md` that includes "how to add a resource kind" (target: one descriptor entry, no new view code).

**Exit:** CI is green on 3 OSes (pending on Windows). An empty TUI opens and quits, restoring the terminal even on panic (done, verified with `--debug-panic`). The KWOK benchmark harness runs.

### Phase 1 — Read-only core (`v0.1`) — "browse anything, fast"

Goal: replace k9s for looking at a cluster, and beat it on large clusters.

- [ ] **Connectivity:**
  - kubeconfig with multiple `KUBECONFIG` files (#829), contexts and namespaces
  - exec-credential and OIDC auth that never blocks the UI, with timeouts and an MFA prompt passed through (#2048)
  - a limited-RBAC degraded mode (#724, #2687)
  - kubeconfig files watched and reloaded live
  - *Partial:* all of these work against the fake API, none has been tried on a real cluster. Credential plugins run without a terminal first; if that fails (or `interactiveMode: Always`) the UI is suspended and the plugin is run with it. A plugin that prompts again at token expiry is re-run the same way, at most every 30 s. Ctrl-C at such a prompt ends the plugin and reports the failed connection (tested on Linux only). Limited RBAC: tables, mixed views, xray, Helm, pulses and `:capacity` fall back to the namespaces you may list (context default and favourites, or the ones you chose), leave out what you may not list and say so; pod usage refused cluster-wide is asked for in the chosen (else default and favourite) namespaces, and reported when none allows it. When the current context's cluster changes (not just its credentials), k9rs reconnects and the view stack starts over.
- [x] **First-run import ([ADR-0005](adr/0005-k9s-config-compatibility.md)):** discover k9s config (all platform paths plus legacy `~/.k9s`) and kubeconfigs (`$KUBECONFIG`, `~/.kube/*`). Show an import preview, then copy settings into k9rs config and reference kubeconfigs by path. `k9rs config import [--update|--yes|--no-import]`
  - *Note:* `config import --update` shows what changed and asks before applying; `--no-import` is a top-level flag only. Imported `hotkeys.yaml` and `jumps.yaml` are applied (see Phase 2).
- [x] **Discovery:**
  - aggregated discovery at startup, cached on disk
  - CRDs added after startup are picked up live (#4274)
  - an alias registry built from short names, singulars and `aliases.yaml`
- [ ] **Data plane ([ADR-0001](adr/0001-watch-driven-data-plane.md)):**
  - `ReflectorManager` with one shared watch per (GVK, scope)
  - `metadata_watcher` for kinds whose columns need only metadata (fixes #4248 secrets)
  - incremental row deltas, batched per frame
  - every source of change covered, including CRDs, metrics, RBAC, kubeconfig files and connection loss (see [the change-detection table](adr/0001-watch-driven-data-plane.md#how-each-kind-of-change-is-detected))
  - *Partial:* shared watches and batched deltas work, CRD and metrics changes are picked up. Secrets, config maps and kinds whose columns are all metadata are watched metadata-only (secrets and config maps take their other columns from the server `Table`), in mixed views and xray too; pulses watches neither. Kubeconfig changes are watched. Changes to Roles and bindings drop cached access answers and update hints and RBAC-limited views (where they cannot be watched, answers expire after a minute).
- [ ] **Resource engine ([ADR-0002](adr/0002-descriptor-driven-resources.md)):**
  - built-in descriptors for the ~40 kinds k9s renders specially
  - every other kind shows the server's printer columns (a custom resource's from its definition, over the watch; otherwise the server-side `Table`), so CRDs work on day one
  - *Partial:* 63 built-in descriptors. Every kind that k9s renders with its own `Header()` has one. The 17 added in wave 7 (priority classes, leases, ingress classes, webhook configurations, limit ranges, quotas, runtime classes, CSRs, CSI drivers and nodes, volume attachments, controller revisions, pod templates, API services, flow schemas, priority levels) have no k9s renderer: k9s shows their server Table, so their columns follow the kubectl printer columns. 17 more are the Flux CD and Argo CD kinds ([ADR-0012](adr/0012-gitops-actions.md)). Custom resources use the `additionalPrinterColumns` of their definition; every other kind the server-side `Table`.
- [ ] **Virtualised table:**
  - format only the visible window
  - sort with typed values (`Quantity`, durations, ints), fixing #3793 and #4423
  - wide mode, column sort keys, marks
  - *Partial:* windowed rendering, typed sorting, wide mode and marks work. Sort keys are name, age and status, plus `shift-o` on the column the cursor is on (`shift-left`/`shift-right` move it, as in k9s). Typed sorting is tested for every column kind. `shift-c` shows, hides and reorders columns, remembered per resource in the state file.
- [x] **Command and filter:**
  - `:` grammar (`:pod kube-system /re -l app=x @ctx`) with a single tested parser
  - `/` filter: regex with smart case (ripgrep), `!` inverse, `-l`, `-f` fuzzy (nucleo)
- [x] **Detail views:**
  - YAML with syntect highlighting and `kubectl describe` style descriptions, search with `n`/`N`, and copy that keeps brackets intact (#4379)
  - secret decode toggle (#1017, #4080)
- [x] **Events view** and an events tab per resource (#784, #1678).
  - *Note:* `:events` lists events, `d` describe ends with the object's events and `shift-e` opens a live table of them. `shift-w` (or `ui.eventMarkers`) adds an `EV` column to single-kind tables that marks objects with a `Warning` event in the last hour.
- [x] **Header and status bar:** context, cluster, version and RBAC badge; cluster name in the terminal title (#1037).
- [ ] **Errors** shown in the UI. Config validation errors appear with line and column (miette).
  - *Partial:* runtime errors reach the status line; problems in `config.yaml`, the companion files and the current context's config are announced at startup and listed with line and column by `:warnings`. Enter on a row shows the offending line. Files are re-checked while running with `ui.reactive`.

**Exit (measured on KWOK):**
- With 50k pods across all namespaces, the first rows render ≤ 1 s after watch sync.
- Scrolling stays ≥ 30 FPS, and filter results update ≤ 100 ms after a keystroke.
- RSS is under half of k9s on the same cluster (the benchmark records both).
- Zero API-server list calls in steady state, only watches. Verified with apiserver audit logs.

*Status 2026-12-27 (fake API, idle 2-core sandbox, medians of 3 runs, see [performance.md](performance.md)):* first rows 43 ms (pass), scrolling 60 FPS (pass; redraws capped at 60), filter mean 59 ms and slowest keystroke 64 ms (pass), RSS 462 MiB loaded with the k9s comparison not yet run, no steady-state list calls apart from metrics polling (pass).

*Status 2027-01-02 (KWOK, 50k pods, M1 Pro laptop, medians of 10 runs, see [benchmark.md](benchmark.md)):* RSS 370 MiB against k9s's 2,291 MiB (pass: 16 %); from start to the pods view 3.8 s against k9s's 11.1 s; filtering for one pod 35 ms against 2.4 s. sofka 0.44.1 on the same cluster showed the pods view in 3.0 s with 1,222 MiB.

### Phase 2 — Daily-driver parity (`v0.5`, public beta)

Goal: a k9s user can switch and not miss anything they use every day.

- [ ] **Logs v1 ([ADR-0001](adr/0001-watch-driven-data-plane.md) §logs):**
  - a bounded ring buffer with a visible "N lines dropped" counter (k9s drops lines silently)
  - automatic reconnect that resumes with `sinceTime` (#1228, #1399, #901)
  - follow, previous, timestamps, wrap, fast horizontal scroll (#1705, #4337)
  - container picker, time ranges, save with a configurable path (#343), local-timezone timestamps (#1302)
  - *Partial:* ring buffer with a dropped-line counter, reconnect with `sinceTime`, follow, previous, timestamps (local/UTC), wrap, container picker, time windows and save work. New pods of a workload join its log view live.
- [ ] **Native operations ([ADR-0004](adr/0004-native-operations.md)):**
  - exec/shell and attach over WebSocket v5, with a `kubectl` fallback for SPDY-only clusters
  - edit with `$EDITOR`, sent as a patch of the changes like `kubectl edit`, with a re-edit on conflict
  - robust suspend and resume, including when the terminal is resized during the edit (#4425)
  - *Partial:* exec, attach and `$EDITOR` edits with conflict handling work, with `--legacy-exec` / automatic `kubectl` fallback. Behaviour on resize and on Windows is not verified on a real cluster.
- [ ] **Actions:**
  - delete with propagation and force, using typed-name confirmation for dangerous deletes
  - scale and restart; set image (#603); ReplicaSet rollback
  - CronJob trigger and suspend; node cordon and drain; kill
  - quick scale (#12); bracketed paste can't trigger actions (#4292)
  - *Partial:* delete (propagation, force), kill, scale, restart, rollback (deployments, replicasets), trigger, suspend, cordon and drain (typed-name confirm) work. A typed confirmation is asked for drain, node shell and debug, helm uninstall, dangerous plugins, any multi-row delete and deletes of namespaces, nodes, CRDs, persistent volumes and cluster roles and bindings. A running drain shows a progress dialog; Esc cancels it and reports what was evicted. Set image is offered on pods and workloads.
- [x] **Port-forward manager:**
  - native kube-rs `Portforwarder` with IPv6 (#4398)
  - forward from a Service to its pods (#4299)
  - a list of active forwards with auto-reconnect
  - Pods, containers, services and workloads, the `PF` marker, k9s's port annotations (a service takes those of the pod behind it), several ports from one dialog, `:pf`, auto-reconnect and opt-in restore. Tested against the fake API, not a real cluster.
- [ ] **Read-only mode,** enforced by the action table rather than per view (#4478), switchable in the UI (#2613). Actions you lack RBAC for are greyed out (`SelfSubjectAccessReview` cache).
  - *Partial:* enforced by the action table, with an RBAC cache; `:readonly` switches it at runtime and the per-context `readOnly` setting applies. `--readonly` cannot be switched off from the UI, nor can a configured `readOnly` unless `k9rs.allowReadOnlyOverride` or `K9RS_ALLOW_READONLY_OVERRIDE=1` allows it. Actions you lack RBAC for are greyed out in the footer and command palette and refused with a reason when pressed. Not run against a real cluster.
- [ ] **Full k9s format support in the importer and runtime ([ADR-0005](adr/0005-k9s-config-compatibility.md)):**
  - `config.yaml` with per-context overrides, all 44 bundled skins, `aliases.yaml` and `hotkeys.yaml`
  - `views.yaml` custom columns from JSONPath, labels and annotations (#755, #605 — the most-wanted request), with exact GVR matching (#4465)
  - `jumps.yaml`, and `plugins.yaml` with every field (`inputs`, `pipes`, `confirm`, `dangerous`, `overwriteOutput`, `override`)
  - key-conflict detection for plugins (#4234)
  - *Partial:* settings, per-context skin, favourites and node-shell gate, skins, aliases, `views.yaml` columns and `plugins.yaml` work. `hotkeys.yaml` and `jumps.yaml` are applied (jump templates are a documented subset of Go templates; `:warnings` names what is not supported); per-context alias, hotkey and plugin files are read too.
- [ ] **Metrics columns** from `metrics.k8s.io` on a separate, slower, cached timer: CPU/MEM, % of requests and limits, node requested vs allocatable (#764, #2723).
  - *Partial:* CPU/MEM columns from `metrics.k8s.io` on their own timer; requests-and-limits coverage is not audited against this list.
- [x] **Clusters the standard TLS client cannot reach ([ADR-0016](adr/0016-tls-workarounds.md)):** opt-in, per context or by flag: X.509 v1 client certificates (`--allow-v1-client-cert`), no TLS session resumption (`--no-tls-resumption`, for servers that answer a resumed session with 401), and a server certificate that is exactly the kubeconfig's CA (`trust_exact_server_cert`, as `tsh proxy kube` serves). Idea from [sofka](https://github.com/nklmilojevic/sofka). Tested against a local TLS server, not the real servers.
- [x] **Remappable keys** with a keymap trie and `k9s`, `vim` and `emacs` presets (#625, #1318): `keymap.yaml`, `--keymap`.
- [ ] **Mouse** (click, wheel, double-click #4377) with a toggle; clipboard via `arboard` plus OSC 52 over SSH.
  - *Partial:* mouse (when `ui.enableMouse` is set) and clipboard (system or OSC 52) work; not verified in a range of real terminals.
- [ ] **Packaging:** static musl, Homebrew, `cargo binstall`, winget (#1697), AUR, Nix, Docker.
  - *Partial:* the cargo-dist 0.34 config and generated `release.yml` (`dist plan` passes, the global build with completions and man pages runs locally, and a host-target archive builds with the `k9rs-<target>/` folder layout), shell and PowerShell installers, the Homebrew formula (tap `cwam/homebrew-tap`), `cargo binstall` metadata, and recipes for Docker, Nix, AUR and winget in `packaging/`. v0.1.0 built and published every archive (musl included), the installers and the Homebrew formulae. Not verified: `cargo binstall`, the Docker image, the Nix build, the AUR package and the winget manifest. crates.io publishing is ready (`cargo publish --workspace --dry-run` passes). The release steps are in [RELEASING.md](RELEASING.md) and the one-off setup in [PUBLISHING.md](PUBLISHING.md).
  - *Also:* signed apt, rpm, pacman and apk repositories (`cargo xtask pkgrepo`, [ADR-0017](adr/0017-linux-package-repositories.md)), tested with throwaway keys in distribution containers. Not published: the signing keys, the host and the upload step are a maintainer's.

**Exit:**
- Parity checklist complete against the k9s feature inventory in [k9s-architecture.md §4](research/k9s-architecture.md#4-complete-feature-inventory), except the items deferred by [ADR-0007](adr/0007-optional-heavy-features.md).
- End-to-end tests on kind cover logs, exec, edit, port-forward, scale, delete and drain.
- No `kubectl` needed on PATH.

### Phase 3 — Beyond k9s (`v1.0`)

Goal: ship the features k9s closed as "not planned" that users still want, plus the best of Lens.

**Logs v2 — best-in-class**
- [x] Combined streams from several pods and containers, coloured per source, selected by workload, label or regex (#827; stern and kubetui).
  - All pods of a workload, or `:logs -l <selector>` / `:logs /<regex>` (pod names), coloured per source, with a source list.
- [x] JSON log mode: detect, pretty-print, filter by field and level, optional `jaq` expressions (#364, 147 👍).
  - Detection, pretty form, level and field filters, and `jaq` expressions (`E`), with unbounded constructs refused.
- [x] Pipe the visible buffer to an external command (#785). Search and highlighting work like ripgrep.
  - `|` / `:pipe` runs a command on the visible buffer (no shell unless chosen), captured or interactive, with saved history; search works.

**Navigation and workspace**
- [x] Back/forward history (#1786, #869), tabs and split panes (#351, #1430).
  - *Note:* `[`/`]` history and `:history` cover tables, YAML, describe, logs, Helm pages, `:diff` and `:logs`. Each tab and pane (at most four panes a tab, all in one direction) has its own views, history, namespace and filter; all share one cluster session.
- [x] Command palette (⌘K-style) over kinds, contexts, actions and recent resources, using nucleo (Aptakube, Lens). On `ctrl-p` (`ctrl-k` is kill).
- [x] Pinned contexts on number keys (Lens Hotbar); saved and default filters (#789); a hide-completed toggle (#678).
  - *Status:* done, on `alt-1`…`alt-9` (`:pin`, `:unpin`), since number keys switch favourite namespaces (k9s).

**Multi-scope views**
- [x] Choose several namespaces at once (#1679): `:pods a,b`, `-n a,b`, multi-select in `:ns`.
- [x] Mixed-kind views (#771) — "workloads" generalised to any user-defined set of kinds: `:pods,svc`, `:workloads`, `k9rs.views`. Rows take the actions and plugins of their own kind; pod and node rows show CPU and MEM.

**Insight**
- [ ] Sparklines and braille charts for pods, containers and nodes (#624). A capacity view of requests and limits vs usage (kube-capacity). Ephemeral-storage and GPU columns (#2095).
  - *Partial:* `:pulses`, `:capacity`, CPU sparklines in pod tables (`k9rs.sparklines`), and ephemeral-storage and GPU columns (wide mode) work. No sparklines for containers or nodes, and no memory sparkline.
- [ ] An owner-reference tree (XRay v2, kubectl-tree) that works for **any** kind, not just six.
  - *Partial:* `:xray` and `X` show a tree whose nodes take the table actions and can be marked; custom resources are found in the root's API group, through `ownerReferences`, and (for ones that own nothing) among the preferred custom kinds, at most 12 kinds in all. It is not proven for arbitrary kinds.
- [ ] Diff of the live object against `last-applied-configuration` and managed fields, shown as a bat-style gutter. Diff the same resource across namespaces or contexts (Aptakube).
  - *Partial:* `shift-d` in a YAML view diffs against last-applied (`m` shows managed fields) and `:diff` compares namespaces or contexts. The last-applied diff names the field manager of each line and follows the object, as do `:diff` (both objects) and the Helm revision diff.
- [x] A browser for `kubectl explain`-style schemas, built from OpenAPI v3 (#1512): `:explain` or `ctrl-o`.
- [x] Why and timeline (ideas from [sofka](https://github.com/nklmilojevic/sofka)): `shift-y` / `:why` explains why an object is unhealthy from evidence (status, the pods and jobs around it, endpoints, warning events), with `→` lines that open the object; `shift-t` / `:timeline` lists its state changes this session, in memory, bounded.
  - *Partial:* pods, workloads, jobs, cron jobs, claims, nodes and services have their own rules, every other kind is judged by its conditions. Ingress and TLS expiry, `HTTPRoute`, HPA, PDB, cert-manager and `ExternalSecret` have none yet ([BACKLOG](BACKLOG.md)). Mixed-kind views do not feed the timeline.

**Workflows**
- [ ] Debug: ephemeral debug containers (#636, #2097), and node shell with its RBAC needs stated clearly (#1001).
  - *Partial:* `shift-d` adds an ephemeral debug container (image, target, kubectl profiles) and attaches; node shell and node debug (`shift-d` on a node, as `kubectl debug node`) are behind the k9s `nodeShell` feature gate; their pods have a deadline (4 h, `k9rs.node_shell.deadline_secs`) and leftovers are swept at the next start. Neither has run on a real cluster, and their RBAC needs are not shown in the UI.
- [x] File copy between a pod and your machine with progress, over a native tar stream (#658): `t` or `:cp`. Links are skipped.
- [x] Create a resource from a template or a blank YAML in `$EDITOR` (#2001, #969): `:create [kind]`, `ctrl-n`, `:apply <file>`.
- [ ] Helm: releases, history, values, diff and rollback, fetching revisions lazily (k9s downloads every revision on each refresh, #4375). Failed and pending releases are shown (#1841).
  - *Partial:* `:helm` with history, values, manifest, notes, diff, and rollback/uninstall through the `helm` CLI. Secret and ConfigMap storage drivers (not SQL).

**Theming:** per-cluster skin selected by a regex (#1487), the system 16-colour theme (#1234), correct truecolor and 256-colour detection under tmux (#4285).

*Status:* done: `k9rs.skins`, the built-in `system` skin, and tmux is asked for the client's `RGB` feature. The tmux query is tested with a stand-in, not a real tmux.

**Exit:**
- Each P0 and P1 recommendation in [feature-requests.md §5](research/feature-requests.md#5-recommendations-for-k9rs) is shipped or explicitly deferred with a reason.
- The Phase 1 performance budgets still hold.

### Phase 4 — Platform (`v1.x`)

- [ ] **Merged multi-cluster views** with a `CONTEXT` column (Aptakube), and a k9s issue that is still open (#4480). One `ClusterSession` per context feeds a merged store.
- [ ] **GitOps status:** Argo CD Applications and Flux Kustomizations and HelmReleases, showing sync, health and drift. *Partial:* tables for the Flux kinds and Argo CD Applications and ApplicationSets (ready, suspended, sync, health, revision, auto-sync) and their actions as patches: reconcile, force reconcile, suspend, refresh, hard refresh, sync, auto-sync off/on ([ADR-0012](adr/0012-gitops-actions.md)). Still to do: which Kustomization or Application manages a row, drift, Argo CD resource trees and per-resource sync, HelmRelease reset, MCP tools.
- [ ] **Security:** read Trivy Operator and Kubescape report CRDs, plus an optional `grype` or `trivy` subprocess scan ([ADR-0007](adr/0007-optional-heavy-features.md)). Show policy, Gateway API and admission-policy views (Lens 2026.5).
- [ ] **Event retention:** a local SQLite store keeps events past the cluster's roughly 1 h default (Radar).
- [ ] **Plugins tier 1:** JSON-RPC over stdio for column providers, custom views and hooks ([ADR-0006](adr/0006-plugin-tiers.md)).
- [x] **`k9rs-mcp`:** a separate MCP server binary that reuses `k9rs-kube`. Read-only by default, with the same RBAC checks (Lens and Radar ship one). Done: tools, read-only resources and resource templates, stdio and Streamable HTTP (bearer token, `Origin` check, loopback by default), see [its README](../crates/k9rs-mcp/README.md). The HTTP transport has no TLS.
- [ ] **Optional AI assistant panel:** bring your own OpenAI-compatible or local endpoint. Opt-in, and every action needs confirmation.
- [x] **Headless modes:** `--check`, `--snapshot text|json|yaml` and `k9rs info` ([ADR-0015](adr/0015-headless-output-and-exit-codes.md); the idea is [sofka](https://github.com/nklmilojevic/sofka)'s).
- [ ] Discover clusters through the `aws`, `az` and `gcloud` CLIs. Auto-update check (#657).

---

## 5. What we deliberately leave behind

| k9s feature or code | Decision |
|---|---|
| Embedded grype and syft scanning | Optional cargo feature or subprocess, off by default ([ADR-0007](adr/0007-optional-heavy-features.md)) |
| Built-in `hey` benchmarks | Deferred. A small `reqwest`-based load tool may return behind a feature |
| Popeye docs (no implementation in the code) | Dropped. Phase 4 security reports replace it |
| `PodSecurityPolicy`, hard-coded deprecated GVRs | Dropped. Discovery decides what exists |
| `cow` Easter egg | Something better, later 🙂 |
| The `model1/pool.go` duplicate, four fsnotify watchers, the `perf`, `slogs` and `color` packages | Replaced by one `notify` watcher service, `tracing` and `tokio` |
| tview `Pages` and form dialogs | ratatui modal stack |

---

## 6. Keeping redundancy out

The project brief asks for redundant code to be caught and removed. That is a
process, not a one-time cleanup:

- **Architecture:** each concept has one owner. One registry, one pod-status function, one action table, one watcher service, one filter engine. Adding a resource kind should be a descriptor entry. A PR that adds a per-kind view file needs a written reason.
- **CI gates:**
  - `cargo-machete` for unused dependencies.
  - `clippy` with `-D warnings`.
  - A copy-paste detector (`jscpd`, or `similarity-rs` if it is good enough) over `crates/`, with a low threshold that ratchets down.
  - `cargo-llvm-cov` coverage, so dead code shows up as uncovered.
  - `cargo-deny` for duplicate crate versions.
- **Review checklist:** "Does this duplicate an existing helper? Could it be a descriptor or config entry instead of code?"
- **Quarterly pass:** a `cargo-udeps` and dead-code sweep, tracked as an issue.

---

## 7. Risks and open questions

| Risk | Mitigation |
|---|---|
| kube-rs has no SPDY, so some old or proxied clusters can't exec or port-forward | `kubectl` fallback behind `--legacy-exec`, detected automatically on a protocol failure |
| No typed `metrics.k8s.io` or server-side `Table` types in kube-rs | Small in-house serde types and a `Quantity` parser in `k9rs-core`, property-tested |
| ratatui 0.31 breaking changes | Pin `~0.30`. Isolate widget use inside `k9rs-tui`. Plan one migration PR |
| MSRV 1.95 is recent | Accept it, and document it clearly. Distribute binaries so most users never compile |
| `serde-saphyr` key order when emitting k8s YAML | Prototype in Phase 0. Fall back to `serde_json::Value` with `preserve_order` |
| Embedded terminal pane (`tui-term`) for exec vs suspend-and-spawn | Phase 2 ships suspend-and-spawn. An embedded pane is a Phase 3 spike |
| k9s config compatibility drifting as k9s evolves | Compatibility tests against k9s's own JSON Schemas and `testdata/`. Pin to a k9s version per k9rs release |
| Scope creep from Lens-style features | The Phase 3 and 4 exits need the Phase 1 performance budgets to still hold |

**Decided 2026-12-21:**
1. Licence: the most free option, **Unlicense OR MIT** (ripgrep's choice), in [ADR-0009](adr/0009-license.md).
2. Config: on first run, **discover and import** k9s config into k9rs's own config. Kubeconfigs are referenced by path rather than copied, so credentials never go stale or get duplicated ([ADR-0005](adr/0005-k9s-config-compatibility.md)).
3. Kubernetes versions: **follow kube-rs**, the latest and 5 below, currently 1.32–1.37 ([ADR-0010](adr/0010-kubernetes-version-support.md)).
4. Name: **k9rs** stays. Alternatives considered were whippet, sheltie and ferrok; `k9rs` is free on crates.io.

---

## 8. Checkpoints

| Checkpoint | What it means |
|---|---|
| `docs/research/*` committed | Research frozen as of 2026-12-20 |
| `docs/ROADMAP.md` + `docs/adr/0001-0010` | Plan proposed; ADRs 0005, 0009 and 0010 accepted, the rest move to *Accepted* after review |
| Tag `v0.0.1` | End of Phase 0 |
| Tag `v0.1.0` | Read-only core plus the scale benchmark results |
| Tag `v0.5.0` | Parity beta |
| Tag `v1.0.0` | Beyond k9s |
