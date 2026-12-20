# k9rs — Rust ecosystem & prior-art research

Date: 2026-12-20. Versions below were read from the crates.io API (`max_stable_version`, `updated_at`) on this date, or from `Cargo.toml` files in shallow clones of the repos (read-only reference clones, never built). Anything marked **(unverified)** comes from background knowledge and was not checked in this session.

---

## 1. Kubernetes client

**Recommended:** `kube` **5.3.0** (released 2026-12-05; `rust-version = 1.95.0`; I only read the crates.io `rust_version` field and the repo `Cargo.toml`). `kube-runtime` 5.3.0, `kube-client` 5.3.0 and `k8s-openapi` **0.29.0** (2026-10-28; feature flags `v1_33` … `v1_37`).

Release cadence is high (5.2.0 on 2026-11-24, 5.3.0 on 2026-12-05). The changelog shows active fixes to exec/attach, exec-plugin errors and reflector store readiness.

### Capabilities verified in the kube source

| Need | kube-rs support |
|---|---|
| Watch and cache | `kube_runtime::watcher` with `ListSemantic`, `streaming_lists()` (WatchList), `page_size`, `labels`/`fields` selectors and bookmarks. `reflector::{store, Store}` gives an in-memory cache. `metadata_watcher` watches `PartialObjectMeta` only, which is a big memory saving for list views of huge clusters. Also `unstable-runtime` (`subscribe`, `stream-control`) for fanning one reflector out to many subscribers (`ReflectHandle`). |
| CRDs and arbitrary kinds | `kube::api::DynamicObject` and `ApiResource`. `kube::discovery::Discovery` offers `run()`, `run_aggregated()` (single aggregated-discovery request), `filter`/`exclude`, `resolve_gvk` and `resolve_typemeta`. The same `watcher` and `reflector` work on `Api<DynamicObject>`. |
| Exec / attach | `Api::<Pod>::exec` and `attach` (`kube-client/src/api/remote_command.rs`). WebSocket only, subprotocols `v4.channel.k8s.io` and `v5.channel.k8s.io`. `v5` supports closing stdin. Feature `ws`. |
| Port-forward | `api/portforward.rs`, WebSocket-based, with a `Portforwarder` and per-port duplex streams. |
| Kubeconfig | `Kubeconfig::read_from`; `KUBECONFIG` multi-file handling with `Kubeconfig::merge` (`config/file_config.rs`). Contexts, namespaces and `ConfigOptions` overrides are supported. In-cluster config is supported too. |
| Auth | Exec credential plugins (`ExecConfig`, `RefreshableToken::Exec`, token refresh, `ExecInteractiveMode`). `oidc` and `oauth` features (GCP application-default credentials, OIDC refresh). Static token, basic auth and client certs. Proxy features: `http-proxy`, `socks5` (and `socks5h` since 5.2.0), `no_proxy`. |
| TLS | `rustls-tls` (with `aws-lc-rs` or `ring`) or `openssl-tls`. Note 5.2.0 fixed a vulnerability (GHSA-hm5x-4x3m-4w8m) where `openssl-tls` also trusted OpenSSL's default roots. **Prefer `rustls-tls`** (also what makes static musl builds easy). |
| Debug | `kubelet-debug` feature (kubelet debug endpoints). |
| Misc | `Api::patch` with server-side apply and `jsonpatch`; `kube::runtime::wait` helpers; `Event` publisher; `cel` and `admission` features (not needed). |

### Gaps and risks vs client-go

1. **No SPDY.** kube-rs exec/attach/port-forward use WebSockets only. Since k8s 1.29/1.30, `kubectl` itself defaults to WebSocket for exec/port-forward and API servers that support it work. Very old clusters and some proxies (SPDY-only) will not work. client-go keeps SPDY as a fallback. This is a documented compatibility gap. Mitigation: `--legacy-exec` fallback that shells to `kubectl` (this is what kdash does for port-forward, see §5).
2. **No typed metrics API.** `k8s-openapi` does not include `metrics.k8s.io` types. The `kube-core` discovery code only special-cases pluralisation of `NodeMetrics`/`PodMetrics`. Define our own `PodMetrics`/`NodeMetrics` structs (or use `DynamicObject`) and implement CPU/memory quantity parsing ourselves. `kube-quantity` 0.9.0 exists (2025-03, stale), so a small in-house `Quantity` parser is likely better. `kubectl-view-allocations` 3.2.0 (2026-11-15) is another reference for allocation maths.
3. **No built-in "table" printer.** k9s relies on the server-side `Accept: application/json;as=Table;v=v1;g=meta.k8s.io` for per-resource columns. kube-rs has no typed `Table` response. Do it with a raw request via `Client::request_text` / `Request` and our own `meta.k8s.io/v1 Table` serde type. Important for CRDs with `additionalPrinterColumns`. (Not verified that kube-core ships a Table type; I found none in `kube-core/src` by name.)
4. **Auth providers.** The legacy in-tree `gcp`/`azure` `auth-provider` stanzas are only partially handled (GCP via `oauth`; Azure/AWS expected to go via exec plugins). Test against EKS/GKE/AKS exec plugins explicitly.
5. **No informer resync / indexers.** `reflector::Store` is a keyed map only; build secondary indexes (by namespace, owner, node) ourselves.
6. **MSRV 1.95** is very recent; our MSRV effectively = kube's.
7. **k8s-openapi** one-version-per-build feature flag (`v1_xx`); k9rs must pick a cluster-version window. Mostly irrelevant if we mostly use `DynamicObject` for views and typed only for mutating actions. Note both kdash and kubetui use `k8s-openapi` 0.28 / `kube` 4.x (kdash `earliest`, kubetui `latest`). Both lag one major behind.

### Alternatives considered
- `kubers`/`k8s-client` style crates: not evaluated; kube-rs is the de-facto standard (105M downloads).
- Shelling out to `kubectl`: only as a fallback for SPDY and for plugin parity.

### Borrow this pattern
- One **reflector per (GVK, namespace-scope)**, owned by a "resource manager" task, exposing `Store` (read) and a change `broadcast` (wake up UI). This is the client-go informer analogue that k9s uses. Neither kdash nor kubetui does this: both **poll** with `list` (kubetui has no `watcher`/`reflector` usage in `src/`; kdash uses `list` plus a file watcher only for kubeconfig). Using watch/reflectors is a real differentiator.
- Use `metadata_watcher` for light list views (e.g. "all resources" browsers) and upgrade to full watch only for the selected GVK.
- Use `Discovery::run_aggregated()` at start-up and on `CRD` events to populate the resource/alias list (k9s `:` command aliases).

---

## 2. TUI

**Recommended:** `ratatui` **0.30.2** (2026-06-19; MSRV 1.88.0), `crossterm` **0.29.0** (2025-04-05).

Since 0.30.0 ratatui is a modular workspace: `ratatui-core` 0.1.2, `ratatui-widgets` 0.3.2, `ratatui-crossterm` 0.1.2 (also `-termion`, `-termwiz`, `-termina` backend crates, `ratatui-macros` 0.7.2). The repo's `BREAKING-CHANGES.md` already lists a v0.31.0 section (unreleased as of today; crates.io max stable is 0.30.2). Planned 0.31 changes that matter: `Paragraph::scroll` takes `(usize, usize)`, `HighlightSpacing` is split into list and table variants, `scrolling-regions` feature removed, `Scrollbar` thumb fix. Pin `~0.30` and expect a migration.

Both kdash and kubetui use ratatui 0.30 (`kdash`: `default-features=false, features=['crossterm','layout-cache']`).

### Ecosystem crates (verified versions)

| Crate | Version | Status / use |
|---|---|---|
| `ratatui-textarea` | 0.9.5 (2026-11-28) | Maintained successor/fork of `tui-textarea`. gitui uses `ratatui-textarea = 0.8`. Use for the YAML edit box, command prompt, filter box. |
| `tui-textarea` | 0.7.0 (2024-10-22) | **Stale**, avoid. |
| `tui-input` | 0.15.6 (2026-12-11) | Lightweight single-line input; good for `:` command and `/` filter prompts. |
| `tui-tree-widget` | 0.24.1 (2026-08-09) | Tree view (owner-reference tree / xray). |
| `tui-widgets` | 0.7.12 (2026-09-24) | Umbrella of `tui-scrollview`, popups, etc. `tui-scrollview` 0.6.8. |
| `ratatui-image` | 12.0.0 (2026-12-19) | Sixel/kitty/iTerm images. Low priority (maybe for graphs). |
| `throbber-widgets-tui` | 0.11.1 (2026-06-19) | Spinners. |
| `tachyonfx` | 0.25.3 (2026-12-05) | Effects/animations; optional polish. |
| `tui-term` 0.3.4 / `vt100` 0.18.1 / `alacritty_terminal` 0.26.0 / `portable-pty` 0.9.0 | | Embedding a terminal pane (for in-TUI `exec` shell instead of suspend-and-spawn). `tui-term` + `vt100` is the usual path. Needs prototyping: resize handling, mouse, alt-screen apps. |
| `ratatui` built-in `Chart`, `Sparkline`, `Gauge`, `BarChart`, `Canvas`, `Scrollbar`, `Tabs` | | Enough for CPU/mem sparklines per pod. |

### crossterm vs termion vs termwiz
- **crossterm 0.29**: default, cross-platform incl. Windows, has `EventStream` (async via `event-stream` feature). Downloads 263M. Last release 2025-04, slow cadence but stable. **Choose it.**
- termion: Unix only, no async stream. Reject.
- termwiz 0.23.3 (2025-03): WezTerm's lib; richer (hyperlinks, images) but fewer examples. Reject for now; ratatui-termwiz keeps this open.
- Because ratatui 0.30 is backend-modular, put terminal I/O behind our own thin `Tui` struct (as in the ratatui template `tui.rs`) so a backend swap is cheap.

### Async event loop
- `tokio` **1.55.0**; `crossterm::event::EventStream` (futures `Stream`) + `tokio::select!` over: terminal events, a tick interval, a render interval (decoupled, e.g. 30-60 FPS cap, redraw only when "dirty"), and an `mpsc::UnboundedReceiver<Action>`.
- ratatui's own `ratatui/templates` repo ships `component`, `simple-async`, `event-driven-async` templates (verified in clone). The `component` template's `Component` trait: `register_action_handler(tx)`, `register_config_handler`, `init(size)`, `handle_events(Option<Event>) -> Result<Option<Action>>`, `handle_key_event`, `handle_mouse_event`, `update(Action)`, `draw(frame, area)`. Files: `action.rs`, `app.rs`, `tui.rs`, `config.rs`, `components/`.
- kubetui instead uses threads + crossbeam bounded channels (input thread, 200 ms tick thread, Kube tokio worker, render thread) and a `Message` enum. Workable but we'd rather be pure tokio.

### Architecture recommendation (TEA + components)
- `Action` enum is the single mutation path (TEA "Msg"). Key events -> keymap -> `Action`. Background tasks send `Action::ResourceChanged(gvk)` etc.
- A `View` stack (like k9s's page stack): `Table(gvk)`, `Yaml`, `Logs`, `Describe`, `Help`, `Xray`, ... each implementing `Component`. Overlays (prompt, dialog, filter) sit on top.
- **Never block the render task**: all kube I/O in spawned tasks, UI reads `Store` snapshots.

### Mouse support
- crossterm `EnableMouseCapture`, `Event::Mouse(MouseEvent{kind, column, row, modifiers})`. ratatui widgets have no hit-testing; record clickable `Rect`s during `draw` into a per-frame `HitMap` (list of `(Rect, ClickTarget)`) and consult it in the next mouse event (kubetui and gitui do similar). Mouse capture breaks native text selection, so provide `--no-mouse`/toggle and rely on Shift-drag in most terminals.

### Rendering 10k+ row tables
- Verified in `ratatui-widgets/src/table.rs`: `render_rows` computes `visible_rows(state, area)` and only iterates `skip(start).take(end-start)`, so painting is O(visible). **But** a `Table` is built from `Vec<Row>`; building 10k `Row`s per frame costs allocations. Pattern: keep the data model as `Arc<[RowData]>` sorted/filtered *once per change* (not per frame); each frame build `Row`s only for the window `[offset, offset + height + margin]`, and give ratatui a `TableState` whose selection is window-relative, or write a custom `StatefulWidget` that renders cells directly to the `Buffer`.
- Pre-compute column widths on data change, not per frame (the `layout-cache` feature caches Layout solves; keep it enabled).
- Coalesce watch events: mark dirty and redraw at most N times/s.
- Sorting/filtering on a blocking thread (`spawn_blocking` / rayon) with `nucleo` (§5) doing incremental matching.

### Risks
- crossterm release cadence is slow; Kitty keyboard protocol/modified-key support needs opt-in flags (`PushKeyboardEnhancementFlags`).
- ratatui 0.31 will have breaking changes (see above).

---

## 3. Patterns from ripgrep

Verified from clone of `BurntSushi/ripgrep` (workspace `version = 16.0.0`, `edition = 2024`, `rust-version = 1.96` in the clone's workspace `Cargo.toml`).

**Workspace layout** (`crates/`): `core` (the binary; flags, haystack building, search glue), `globset`, `grep` (facade), `cli`, `matcher` (`grep-matcher` trait), `pcre2`, `printer`, `regex` (`grep-regex` adapter), `searcher`, `ignore`. Takeaway: tiny, independently-publishable crates with narrow traits (`Matcher`), and a thin `core` binary crate that wires them.

**Directly reusable crates (verified versions):**
- `regex` **1.13.2** (2026-11-19). Use for `/` filters, `:` command parsing and log filtering. Automata-based with linear-time guarantees, so a user-entered regex cannot ReDoS the UI. Build with `RegexBuilder` and prefer `case_insensitive` toggling for smart-case (below).
- `globset` **0.4.22**; `ignore` **0.4.35**. `ignore` is a directory walker, **not useful for k9rs**, except `globset` for namespace/resource allow/deny patterns (like `ignored-namespaces` in the config). `ignore::overrides` is not needed.
- `grep-searcher` **0.1.18** (2026-11-22) + `grep-regex`/`grep-matcher`: a line-oriented searcher over `Read`/slice sources with context lines (`-A/-B/-C`), binary detection and line terminator handling. Plausible for **log search** (search buffered logs with context), but its API is built for files/readers; for a ring buffer of log lines it is simpler to run `regex::Regex::is_match` per line and compute context ourselves. Recommendation: use `regex` directly; consider `grep-searcher` only if we export logs to file and search on-disk dumps (`kubectl logs --since` style).
- `bytecount`/`memchr` indirectly via regex; `memchr` is useful for fast newline splitting of log chunks.

**Patterns to borrow**
- **Smart case**: if the pattern has no uppercase chars → case-insensitive, else case-sensitive. Implement in a shared `FilterSpec::compile(&str)`; default on in the `/` filter, with `--case-sensitive/-s`, `--ignore-case/-i` equivalents in config. ripgrep's flag definitions are in `crates/core/flags/defs.rs`; the parser is a hand-rolled `lexopt`-based layer (`parse.rs`, `lowargs.rs` -> `hiargs.rs`: *low-level args parsed verbatim, then "high-level" args derived with validation*). Borrow the low→high split for CLI + config merging.
- **Config file via env var**: `RIPGREP_CONFIG_PATH` (verified in `crates/core/flags/config.rs`) points at a file of one-arg-per-line flags prepended to the CLI. For k9rs: `K9RS_CONFIG` (plus `K9S_CONFIG_DIR`/`XDG_CONFIG_HOME` compatibility) and `--no-config`.
- **Parallelism**: ripgrep's parallel walker uses a work-stealing pool plus per-thread buffered writers to avoid interleaving. Analogue for k9rs: parse/sort/filter large lists in parallel (`rayon`, which kubetui already uses), and log decoding in per-pod tasks with bounded channels. Not much else applies.
- **Testing**: ripgrep has a heavy integration-test suite in `tests/` that drives the real binary against temp dirs with a small test harness (`WorkDir`). k9rs analogue: a `kwok`/`kind` harness that spins up a cluster, and golden tests of rendered buffers (§7). Also the `PROPTEST`-style approach for the matcher traits; not essential.
- **Performance culture**: benchmark suite (`benchsuite`), `--debug`/`--trace` flags. Add a `--bench-render` hidden mode that renders N frames of a 50k-row fixture.

---

## 4. Patterns from bat

Verified from clone of `sharkdp/bat` (workspace `version = 0.27.0`, `rust-version = 1.88`; crates.io `bat` **0.27.0**, 2026-11-28).

- **syntect 5.3.0** (2025-09-27). bat's features: `regex-onig` (default engine; C dependency oniguruma) or `regex-fancy` (pure Rust). kdash uses `syntect` with `default-fancy` (pure-Rust, no C toolchain), which is what we want for static musl builds. `syntect-tui` 3.0.6 converts syntect styles to ratatui styles (check it targets ratatui 0.30 before adopting, or write the ~30-line converter yourself).
- **Two-stage asset loading**: bat compiles `.sublime-syntax`/`.tmTheme` into `assets/syntaxes.bin` and `assets/themes.bin` (bincode `1.0`, listed in bat's `Cargo.toml`), built by `bat cache --build`, and loaded lazily at runtime (`src/assets.rs`, `src/assets/`). The syntax set is *lazy-loaded per syntax* because deserialising all of them is slow. k9rs only needs **YAML, JSON, plain-log, and a few others** (e.g. Dockerfile, shell, TOML for ConfigMap content), so: `build.rs` or an `xtask` generates a small `syntaxes.bin` (`syntect::dumps::dump_to_uncompressed_file` or `dump_binary`) embedded with `include_bytes!` ⇒ startup well under a few ms. Support a user theme dir (`$K9RS_CONFIG/themes/*.tmTheme`).
- **bat as a library**: bat has `PrettyPrinter` and a `application` feature gate (`build-assets`, `clap`, etc.). Depending on `bat` as a library pulls `regex-onig` or `regex-fancy` plus `gix`; too heavy. Prefer `syntect` directly.
- **Themes/colors**: bat handles 24-bit vs 256-colour terminals and `COLORTERM`; copy the approach: detect truecolor, otherwise downsample syntect colours to the 256 palette; support ANSI theme (`ansi`) that uses terminal palette so syntax colours follow the terminal theme. Also `NO_COLOR`.
- **Pager integration** (`src/pager.rs`, `paging.rs`; `minus` 5.8.0 is used for built-in paging; `pager` crate is stale since 2022). For k9rs the "pager" is the TUI itself (scrollable view), but offer `--paging`/`$PAGER` style handoff for "view in external pager": suspend TUI (leave alt screen), spawn `$K9RS_PAGER`/`bat --paging=always` with the content piped via stdin, restore the TUI. This is also how `$EDITOR` handoff works for `edit`.
- **Config file** (`src/bin/bat/config.rs`): `BAT_CONFIG_PATH` env var + XDG default; one-arg-per-line; precedence CLI > env > file. Same low-level design as ripgrep.
- **Git integration indicators** (`git` feature -> `gix`; `diff.rs`): bat computes line-level changes against `HEAD`, shown in the gutter as `+ ~ -`. **Idea for k9rs**: compute a diff between the *live object* and `kubectl.kubernetes.io/last-applied-configuration` (annotation) or a manifest on disk (`k9rs diff -f file.yaml`), and show gutter markers in the YAML view. Implement with `similar` **3.3.0** (2026-12-12), rendering with `Changeset`/`TextDiff` (unified, inline word diff). Do not depend on `gix` (0.91.0) or `git2` (0.22.0).
- **Syntax mapping** (`src/syntax_mapping`): filename → syntax mapping in config. Analogue: GVK/resource-kind → syntax, e.g. Secret `data` values decode base64 and highlight by guessed type.

Risk: `serde_yaml` is **deprecated** (`0.9.34+deprecated`, 2024-03). bat itself still depends on `serde_yaml 0.9.28` at build time; for k9rs see §7 for alternatives.

---

## 5. Other relevant Rust CLI/TUI prior art

Verified items are from read-only reference clones of each repo.

### kdash (`kdash-rs/kdash`, v2.1.2 in clone; last commit 2026-12-01)
Deps: `kube 4.2.0` (features `socks5 http-proxy client rustls-tls oidc oauth ws`), `k8s-openapi 0.28.0` (`earliest`), `ratatui 0.30`, `crossterm 0.29`, `syntect 5.3.0 default-fancy`, `serde-saphyr 1.0.1` (YAML), `kubectl-view-allocations`, `copypasta`, `notify`, `human-panic`, `tokio`, `clap`, `glob-match`, `simplelog`.
Lessons:
- Module-per-resource `app/*.rs` (pods, deployments, ... ~30 files), `ui/`, `handlers/`, `network/` (async I/O thread with request enum), `event/`. Simple, but lots of duplication per resource ("redundant code" the project goal wants removed). A **generic resource table** driven by a descriptor (`GVK` + column extractors) avoids this.
- It **polls** (`list`) rather than watches, and **shells out to `kubectl port-forward`** (comment in `app/port_forward.rs`) and for other commands. Shows kube-rs's SPDY/WebSocket gap is real in practice or at least inconvenient; do native WebSocket forwarding with kubectl fallback.
- Uses file-watcher (`notify`) on kubeconfig for live context sync. Good idea, copy it.
- Has a "troubleshoot" module and a `dynamic.rs` for CRDs. Worth studying.
- Config uses `serde-saphyr` and has a comment about YAML 1.1 vs 1.2 booleans (`n`/`y`), a concrete serde_yaml-replacement gotcha.

### kubetui (`sarub0b0/kubetui`, v1.14.0; last commit 2026-12-16)
Deps: `kube 4.0`, `k8s-openapi 0.28 latest`, `ratatui 0.30` (features `serde`), `nucleo-matcher 0.3.1` (fuzzy), `arboard 3.4` (clipboard, wayland), `figment 0.10.19` (yaml+env config), `jaq-core/jaq-std/jaq-json` (jq filters on JSON, jq-in-TUI), `jmespath`, `nom 8` (query/filter language), `rayon`, `crossbeam`, `enum_dispatch`, `log4rs`, `mockall`, `rstest`, `pretty_assertions`.
Lessons:
- Thread + crossbeam channel architecture documented in `CLAUDE.md`; each feature has `Worker`/`InfiniteWorker` traits (`src/workers/kube/worker.rs`), pollers per feature. Polling, not watching.
- Feature modules (`features/pod`, `config`, `network`, `event`, `yaml`, `api_resources`, `context`, `namespace`) mirror UI tabs.
- Has a real **query language** (nom parser) and **jq** filtering of YAML/JSON, a neat power-user feature k9s lacks.
- No exec / port-forward in `src/` (grep found no usage).
- Tests: `rstest`, `mockall`, `pretty_assertions`, `indoc`; figment `test` feature for config tests.

### nucleo (`helix-editor/nucleo`)
- Crates: `nucleo` **0.5.0** (2024-04-02), `nucleo-matcher` **0.3.1** (2024-02-20). Repo still receives commits (last 2026-06-23) but crate releases are infrequent; API is stable enough. `nucleo` = async/multithreaded "picker" engine (injector + snapshot, background thread pool, incremental re-matching when the pattern is extended). `nucleo-matcher` = the sync scoring core (fzf-v2-like with Unicode normalisation, smart case via `CaseMatching::Smart`). kubetui uses `nucleo-matcher`.
- **Use `nucleo` for every filter box and the `:` resource picker / context & namespace pickers**, with the injector fed by the reflector. `fuzzy-matcher` 0.3.7 (2020) and `strsim` 0.11.1 are inferior/stale; `skim` 5.9.0 is a full fzf clone binary/library (heavier).
- Design: keep fuzzy matching as *opt-in mode* (`/` regex à la k9s, `/~` or `?` fuzzy). k9s semantics: `/pattern` regex, `/!pattern` inverse, `/-l label` label filter, `/-f` fuzzy. Keep all four.

### gitui (`gitui-org/gitui`)
- Workspace: `asyncgit`, `filetreelist`, `git2-hooks`, `git2-testing`, `invalidstring`, `scopetime`, plus app crate. Uses `ratatui 0.30`, `crossterm 0.29`, `ratatui-textarea 0.8`.
- **Async job architecture** (`asyncgit/src/asyncjob/mod.rs`, verified): `trait AsyncJob { type Notification; type Progress; fn run(&mut self, RunParams) -> Result<Notification>; }` + `AsyncSingleJob<J>` that runs one job at a time on a thread pool, **coalescing**: if a new job is submitted while one is running, only the latest is kept ("pending"), then runs. Results are polled via `take_last()` after a notification is sent over a channel; progress reported through `Arc<RwLock<P>>`. Borrow for expensive recomputes (sort/filter/format of 50k rows, YAML render+highlight of huge objects, log search): "latest wins" jobs prevent a backlog while typing in the filter box.
- Also `cached/` for memoised queries, and a key-config RON file (`KEY_CONFIG.md`, `vim_style_key_config.ron`) with user-overridable keybinds and themes (`THEMES.md`).

### bottom (`ClementTsang/bottom`, 0.30.2-compatible ratatui)
- Deps: `ratatui 0.30.2`, `ratatui-core 0.1.2`, `ratatui-crossterm 0.1.2`, `crossterm 0.29`; **`schemars 1.2.2` behind a `generate_schema` feature**, and a checked-in `schema/` directory with a JSON schema per release (`schema/v0.12.0`, …, `nightly`). That's exactly the pattern for editor auto-completion of config: generate with `schemars`, commit the schema, publish to a stable URL, add `# yaml-language-server: $schema=…` / `#:schema` header (taplo/tombi style).
- Charts: custom time-series chart with legend, expanded "maximize widget" mode, and dynamic scaling. For k9rs pod CPU/memory charts, use ratatui `Chart` with a rolling window buffer; steal bottom's idea of time-based X axis and auto-scaled Y.
- Also demonstrates a strong docs/ and sample_configs layout.

### yazi (`sxyazi/yazi`)
- Large workspace of ~20+ crates (`yazi-actor`, `yazi-adapter` (image protocols), `yazi-binding`, `yazi-boot`, `yazi-config`, `yazi-core`, `yazi-dds`, `yazi-emulator`, `yazi-ffi`, …). Uses **`mlua 0.12.3`** with features `async macros serde anyhow error-send lua55 userdata-wrappers`, i.e. plugins in Lua with async support. `AGENTS.md` documents conventions. Notable: an **actor model** crate (`yazi-actor`) executing actions, and a DDS (data distribution service) to talk between instances.

### zellij (`zellij-org/zellij`)
- Plugins compiled to **WebAssembly** (`zellij-tile` SDK crate; host side `zellij-server` uses **`wasmi 1.1.0`** + `wasmi_wasi`, i.e. an interpreter, not a JIT; **I verified `wasmi` in `Cargo.toml`**, my earlier assumption was wasmtime), with protobuf-defined host API. Strong sandboxing and any language, but needs an SDK/ABI per language and large effort.
- Uses `xtask` crate for build/CI tasks, `default-plugins/` shipped in-tree.

### helix / atuin / delta **(unverified, not cloned)**
- helix: keymap trie with `[keys.normal]` TOML tables, sticky submodes, `config.toml` + `languages.toml` + themes with inheritance; `helix-term` is the TUI crate built on `tui` fork. Borrow: **themes with `inherits`**, **keymaps as a trie of key sequences (`g g`)** with a help popup showing continuations (k9s has single-key plus `:` commands only; a trie enables chords). Check crates `crokey` **1.5.1** (2026-10-17) which parses key combos like `ctrl-shift-a` to crossterm `KeyEvent` and supports serde.
- atuin: SQLite history + fuzzy search with a ratatui UI; borrow *searchable command history for `:` prompt*.
- delta: syntect-based diff pager with word-level emphasis; borrow rendering of "diff vs last-applied" with word-level highlights (`similar` provides inline word diffs).

---

## 6. Plugin systems

### k9s compatibility target
Verified from `k9scli.io/topics/plugins/`: files in `$XDG_CONFIG_HOME/k9s/plugins.yaml`, plus directories `$XDG_CONFIG_HOME/k9s/plugins`, `$XDG_DATA_HOME/k9s/plugins`, `$XDG_DATA_DIRS/k9s/plugins`, plus per-context `$XDG_DATA_HOME/k9s/clusters/<cluster>/<context>/plugins.yaml`. A file may be a single snippet, a collection, or a full definition (snippet name taken from filename). Fields documented on the page: `shortCut`, `description`, `scopes` (resource names/short names or `all`), `command`, `args`, `background`. The k9s source (`internal/config/plugin.go`, commit 8aff312) has more fields than the docs page: `override`, `pipes`, `confirm` (*bool), `dangerous`, `overwriteOutput`, and `inputs` (prompted parameters with `name`, `label`, `type`, `required`, `default`, `options`). k9rs must accept all of them. Variables: `$RESOURCE_GROUP`, `$RESOURCE_VERSION`, `$RESOURCE_NAME`, `$NAMESPACE`, `$NAME`, `$CONTAINER`, `$POD`, `$FILTER`, `$KUBECONFIG`, `$CLUSTER`, `$CONTEXT`, `$USER`, `$GROUPS`, `$COL-<COLUMN_NAME>`.

**Tier 0 (MVP, must-have): shell-command plugins**: parse `plugins.yaml` exactly as above (serde with `#[serde(rename_all="camelCase")]`, tolerate unknown fields), expand `$VARS` in `args` (no shell interpretation; pass argv directly via `std::process::Command`; document that this is safer than a shell), suspend TUI when foreground, run async when `background: true`. Everything below is *additional*.

| Option | Crate/version (verified) | Pros | Cons |
|---|---|---|---|
| **External process + JSON-RPC (stdio)** | `tokio::process`, `serde_json`, or `jsonrpsee`; LSP-like | Any language, crash-isolated, no big dependency, a natural generalisation of k9s shell plugins, can stream events (resource selected, context changed) | Process spawn cost, protocol design/versioning work, no in-process UI drawing unless host exposes widget primitives |
| **Lua** | `mlua` **0.12.3** (2026-11-22; yazi uses it with Lua 5.5, async) | Small, fast, familiar to TUI users (yazi, neovim, wezterm), good for keymap/hook/columns scripting | Sandboxing is manual (remove `os`, `io`, `package`), vendored C Lua requires a C compiler (hurts musl cross builds slightly), API surface to maintain |
| **WASM** | `wasmtime` **51.0.2** (2026-12-17), `extism` **1.42.0** (2026-12-07), `wasmi` (zellij) | Strong sandbox, multi-language, versioned ABI | Heavy dependency (wasmtime adds several MB and long compile time), plugin authors need a toolchain; UI rendering via host calls is a big design effort (zellij needed protobuf host API) |
| **Rhai** | `rhai` **1.27.0** | Pure Rust, easy sandbox | Niche language, smaller ecosystem |
| **Deno/JS** | `deno_core` 0.414.0 | JS familiarity | Very heavy, rapid breaking releases; reject |

**Recommendation:** ship Tier 0 (k9s-compatible shell plugins) in v1; add **Tier 1: JSON-RPC over stdio** "extension" processes for column providers, custom views, hooks (these can be written in anything, including Python/Go); consider **Tier 2: Lua via `mlua` with `vendored`+`lua54`** for keymap/hook/column-formatter scripting only if users ask. Defer WASM; reconsider if an ecosystem emerges. Keep the plugin API behind a `k9rs-plugin-api` crate with a `#[non_exhaustive]` event/command enum and a protocol `version` field.

Also support **Krew plugin** invocation (k9s plugins can call Krew plugins): just exec `kubectl-<name>` binaries on PATH.

---

## 7. Cross-cutting

### Config
- `serde` + `figment` **0.10.19** (2024-05-17; kubetui uses it with `yaml`,`env`; layered providers incl. env and `Serialized` defaults; **stale release but widely used**), or `config` **0.15.27** (2026-09-30, actively released). Recommendation: **figment** for layered defaults → file → env → CLI (`Serialized::defaults`, `Env::prefixed("K9RS_")`, `Yaml::file`) *or* `config` if we worry about figment's age. Don't over-index; hand-rolled layering with serde `Deserialize` + `merge` is also fine. Document precedence: CLI > env > project/context config > user config > defaults.
- **YAML library**: `serde_yaml` is deprecated (`0.9.34+deprecated`). Alternatives (verified): `serde-saphyr` **3.1.0** (2026-12-13; used by kdash at 1.0.1), `serde_yaml_ng` 0.10.0 (2024-05, unmaintained-ish fork), `serde_yaml_bw` 2.5.12. kubetui still uses `serde_yaml 0.9.34`. Recommendation: `serde-saphyr` (active) for config and manifest *reading*; for emitting k8s YAML in views, serialise `serde_json::Value` → YAML via the same crate and keep key order (check `preserve_order` behaviour; a risk to verify). Test the "YAML 1.1 booleans" gotcha kdash documented.
- Schema: `schemars` **1.2.3** (2026-10-12), generate JSON Schema for `config.yaml`, `skins/*.yaml`, `plugins.yaml`, `hotkeys.yaml` (the same set k9s has); commit to `schema/` à la bottom; `k9rs config schema` subcommand prints it.
- Dirs: `etcetera` 0.11.0 (bat uses it; true XDG on all platforms) vs `directories` 6.0.0 (2025-01). For k9s compatibility we must match k9s's `adrg/xdg` lookup: `$XDG_CONFIG_HOME/k9s` when set, otherwise the platform default (`~/Library/Application Support/k9s` on macOS, per `internal/config/files.go` and the architecture report §5). `etcetera` can express both strategies. _(Corrected after cross-checking the k9s source.)_
- CLI: `clap` **4.6.10** (derive). Smaller alternatives (`lexopt`, used by ripgrep) are an option if startup/binary size matters; clap is fine.

### Errors
- Library crates: `thiserror` **2.0.21**. Application top-level: `anyhow` **1.0.105** (kdash, kubetui use it) or `color-eyre` **0.6.5** (2025-05, ratatui templates use it; nicer panic reports with restored terminal) or `miette` **7.6.0** (2025-04; fancy diagnostics with source spans: useful for **config/skin/plugins YAML errors with line/column pointers**). Recommendation: `thiserror` in libs, `color-eyre` in the binary (hook installs panic handler that restores terminal), and `miette` only for the config-validation path. `human-panic` 2.0.9 for crash reports (kdash uses it).

### Logging / tracing
- `tracing` **0.1.45**, `tracing-subscriber` **0.3.24**, `tracing-appender` **0.2.6** (file rolling). TUI apps must never log to stdout/stderr; log to `~/.local/state/k9rs/k9rs.log`, level via `K9RS_LOG`/`-l`. Optional `tokio-console` behind feature. (k9s users expect `-l debug` and a `k9s info` command that prints log path.)

### Clipboard
- `arboard` **3.7.0** (2026-10-15) (kubetui uses it with `wayland-data-control`); kdash uses `copypasta`. Choose arboard. Also support **OSC 52** (terminal-sequence clipboard) as fallback for SSH sessions; it needs no crate (base64 + escape sequence; `base64` 0.23 in use by both reference apps).

### Testing
- **Snapshot tests of rendered buffers**: ratatui `TestBackend` (`Terminal::new(TestBackend::new(w,h))`, `terminal.backend()` Display) + `insta` **1.49.0** (`assert_snapshot!`; cargo-insta for review); `similar-asserts` 2.0.0 for readable diffs. Render *Components* in isolation, as ratatui templates encourage.
- **Mocking the kube API**: `tower-test` **0.4.0** (last release **2021-01**, but used in kube-rs's own `kube`/`kube-client` dev-deps, verified) → build `Client::new(mock_service, "default")` and script request/response pairs (`kube-client` docs use this pattern). Alternative: `wiremock` 0.6.5 as an HTTP stub server with `Client::try_from(Config{cluster_url: ...})` (needs a real listener, better for watch/streaming tests and exec/WebSocket). `mockall` 0.15.0 for trait-level mocks (kubetui).
- **Real clusters in CI**: kube-rs CI uses `k3d`/`k3s` (verified in `.github/workflows/ci.yml`; its `e2e/` crate builds an in-cluster test image). For k9rs: `kind` for full-fidelity; **KWOK** (kubernetes-sigs/kwok) for scale tests with thousands of fake nodes/pods, ideal for benchmarking the 10k+ row path **(KWOK details unverified here)**.
- Runner: `cargo-nextest` **0.9.154**; `rstest` 0.29.1 for table tests; PTY-level E2E: `portable-pty` + `vt100` to drive the real binary and assert on the screen.
- Fuzz/property: `proptest` for filter parsing **(unverified version)**.

### Distribution
- `cargo-dist` **0.34.0** (2026-11-02) (releases for GitHub, shell/powershell installers, Homebrew formula generation, `cargo-binstall` metadata, MSI). `cargo-binstall` 1.31.0 for fast installs. Also `cargo install --locked`, Homebrew tap, AUR, nix flake, Docker image (distroless static).
- **Static musl builds**: use `rustls-tls` (no OpenSSL), `syntect` `regex-fancy` (no oniguruma C), `mlua` vendored only if Lua is enabled; allocator: `mimalloc` 0.1.52 on musl (musl's default allocator is slow under multithreading) behind a feature. `cross`/`cargo-zigbuild` for cross-compiles. Release profile: `lto = "thin"`, `codegen-units = 1`, `strip = true`, `panic = "abort"` (but keep `abort` off if we rely on catch_unwind for terminal restore).
- Windows support: kube-rs and crossterm both support it; exec/portforward WebSocket works; test early.

### MSRV policy
- Dependency floor is high: kube 5.3.0 = 1.95.0, ratatui 0.30.2 = 1.88.0, bat = 1.88, ripgrep (in clone) = 1.96. Recommendation: **MSRV = latest stable − 2 releases or kube's MSRV, whichever is higher** (currently 1.95); enforce in CI with `cargo-msrv`/`cargo hack --rust-version` **(unverified tool names)**; document in README; bump only in minor versions. Edition 2024.

---

## 8. Recommended Cargo workspace layout

Modeled on ripgrep (narrow crates behind traits, thin binary), yazi (actor/core split) and gitui (async job crate). Aim: UI-free, testable core; one generic resource engine to avoid the per-resource duplication seen in kdash.

```
k9rs/
├─ Cargo.toml                 # [workspace], shared [workspace.dependencies], lints, profile
├─ rust-toolchain.toml
├─ deny.toml  .config/nextest.toml  dist-workspace.toml
├─ schema/                    # generated JSON Schemas (config, skin, plugins, hotkeys)
├─ xtask/                     # codegen: schemas, syntax/theme dumps, completions, man pages
└─ crates/
   ├─ k9rs/                   # binary; CLI (clap), wiring, panic hook, tracing init
   ├─ k9rs-core/              # domain types (ResourceId/GVK, Row/Column model, Action/Event enums,
   │                          #   Quantity parser, age/duration formatters). No I/O, no UI deps.
   ├─ k9rs-kube/              # kube-rs integration: client/context mgmt, kubeconfig watch,
   │                          #   discovery + alias registry, reflector manager (store + change
   │                          #   notifications), Table-format fetch, metrics.k8s.io, RBAC "can-i",
   │                          #   exec/attach/portforward (+ kubectl fallback), logs streaming
   ├─ k9rs-resources/         # descriptor-driven columns/renderers per GVK (pods, nodes, deploy…),
   │                          #   health/status coloring, sort keys, actions (scale, restart, drain,
   │                          #   cordon, delete, decode secret). Generic fallback for CRDs.
   ├─ k9rs-filter/            # filter language: regex (smart case), inverse, label selector, fuzzy
   │                          #   (nucleo), optional jq/JMESPath; `FilterSpec::compile`
   ├─ k9rs-jobs/              # gitui-style latest-wins async jobs + coalescing + progress
   ├─ k9rs-config/            # serde types, layering (figment/config), k9s-compat loaders
   │                          #   (config.yaml, skins, hotkeys, aliases, views, plugins.yaml), schemars
   ├─ k9rs-highlight/         # syntect wrapper, embedded syntax/theme dump, ratatui style conv,
   │                          #   `similar`-based diff gutter (live vs last-applied)
   ├─ k9rs-plugin/            # plugin model: shell plugin runner, var expansion, JSON-RPC host;
   │                          #   (optional feature) mlua
   ├─ k9rs-tui/               # ratatui components, view stack, theme/skin application, keymap trie,
   │                          #   hit-map for mouse, virtualized table widget, charts, tui event loop
   ├─ k9rs-term/              # (optional) embedded terminal pane (vt100/tui-term) for exec
   └─ k9rs-testkit/           # fake kube Client (tower-test), fixtures, TestBackend helpers,
                              #   kwok/kind harness
```

Dependency direction: `k9rs` → `tui` → {`resources`, `filter`, `highlight`, `plugin`, `config`, `jobs`} → `kube` → `core`. `core` has no heavy deps; `k9rs-kube` must not depend on ratatui, so it can also power a headless `k9rs get`/`export` mode.

## 9. Dependency shortlist (all versions verified on crates.io 2026-12-20 unless noted)

| Area | Crate | Version | Notes |
|---|---|---|---|
| K8s client | `kube` (+`kube-runtime`) | 5.3.0 | features: `client runtime derive ws rustls-tls oidc oauth http-proxy socks5 unstable-runtime` |
| K8s types | `k8s-openapi` | 0.29.0 | pick `v1_xx` feature (v1_33–v1_37 available); needs choice |
| TUI | `ratatui` | 0.30.2 | MSRV 1.88; 0.31 breaking changes pending |
| Terminal | `crossterm` | 0.29.0 | `event-stream` |
| Async | `tokio` | 1.55.0 | |
| Async util | `tokio-util` | 0.7.20 | |
| Text input | `ratatui-textarea` / `tui-input` | 0.9.5 / 0.15.6 | not `tui-textarea` (stale 0.7.0) |
| Tree widget | `tui-tree-widget` | 0.24.1 | |
| Scroll helper | `tui-scrollview` | 0.6.8 | |
| Embedded term | `tui-term` + `vt100` | 0.3.4 + 0.18.1 | prototype |
| Fuzzy | `nucleo` | 0.5.0 | (`nucleo-matcher` 0.3.1) |
| Regex | `regex` | 1.13.2 | |
| Glob | `globset` | 0.4.22 | |
| Log search (optional) | `grep-searcher` | 0.1.18 | likely unnecessary |
| Highlight | `syntect` | 5.3.0 | `default-fancy`, custom dumps |
| Diff | `similar` | 3.3.0 | |
| YAML | `serde-saphyr` | 3.1.0 | replaces deprecated `serde_yaml` |
| JSON | `serde_json` | (not verified) | |
| jq-style filter | `jaq-core` | 3.1.2 | (kubetui uses jaq-core 2.2.1; API changed—verify) |
| JSONPath | `jsonpath-rust` | 1.0.13 | for `-o jsonpath`-like columns |
| Config | `figment` / `config` | 0.10.19 / 0.15.27 | pick one |
| Schema | `schemars` | 1.2.3 | |
| CLI | `clap` | 4.6.10 | |
| Dirs | `etcetera` | 0.11.0 | |
| Key parsing | `crokey` | 1.5.1 | verify ratatui/crossterm 0.29 compat |
| Errors | `thiserror` / `color-eyre` / `miette` | 2.0.21 / 0.6.5 / 7.6.0 | |
| Logging | `tracing`, `-subscriber`, `-appender` | 0.1.45 / 0.3.24 / 0.2.6 | |
| Clipboard | `arboard` | 3.7.0 | + OSC 52 |
| File watch | `notify` | 9.0.1 | kubeconfig & config hot-reload |
| Time | `jiff` | 1.1.1 | (ratatui-calendar moved to jiff; kubetui uses 0.2) vs `chrono` 0.4.46 |
| Plugins (opt.) | `mlua` | 0.12.3 | `lua54`/`lua55`, vendored |
| Plugins (opt.) | `wasmtime` / `extism` | 51.0.2 / 1.42.0 | deferred |
| Panic reports | `human-panic` | 2.0.9 | |
| Allocator | `mimalloc` | 0.1.52 | musl builds |
| Tests | `insta` | 1.49.0 | |
| Tests | `rstest` | 0.29.1 | |
| Tests | `mockall` | 0.15.0 | |
| Tests | `similar-asserts` | 2.0.0 | |
| Tests | `tower-test` | 0.4.0 | stale (2021) but used by kube-rs |
| Tests | `wiremock` | 0.6.5 | |
| Tests | `cargo-nextest` | 0.9.154 | tool |
| Release | `cargo-dist` | 0.34.0 | tool |

## 10. Top recommendations / decisions to make

1. Use **watch/reflector** (kube-runtime) as the data plane. This is the clearest technical edge over kdash/kubetui (both poll).
2. Build **one generic, descriptor-driven resource table** with server-side Table format for columns; typed code only for actions. This removes the per-resource duplication kdash has.
3. Accept the **WebSocket-only exec/port-forward** gap with a `kubectl` fallback for legacy clusters.
4. Use **nucleo** + **regex smart-case** for filtering; gitui-style **latest-wins jobs** for expensive recomputes.
5. Embed a **minimal syntect asset bundle** (YAML/JSON/logs) via a bat-style binary dump; add **diff-vs-last-applied** gutter via `similar`.
6. Plugins: **k9s `plugins.yaml` compatibility first**, JSON-RPC stdio second, Lua/WASM later.
7. Generate **JSON Schemas** with schemars (bottom's pattern) for all config files.
8. Open items to verify before implementation: serde-saphyr key-order/emit behaviour for k8s YAML; `crokey`/`syntect-tui`/`jaq-core 3` compat with ratatui 0.30; `tui-term` embedded exec pane viability; whether a kube-rs `Table` type exists or we write our own.

## Sources

- crates.io API (`https://crates.io/api/v1/crates/<name>`) for all versions/dates/downloads/MSRV above, queried 2026-12-20.
- https://github.com/kube-rs/kube (shallow clone: `CHANGELOG.md`, `kube-client/src/{api/portforward.rs,api/remote_command.rs,client/auth/mod.rs,config/file_config.rs,discovery/mod.rs}`, `kube-runtime/src/watcher.rs`, `.github/workflows/ci.yml`, `Cargo.toml`)
- https://github.com/ratatui/ratatui (`ARCHITECTURE.md`, `BREAKING-CHANGES.md`, `ratatui-widgets/src/table.rs`, `ratatui/Cargo.toml`)
- https://github.com/ratatui/templates (`component/template/src/components.rs`)
- https://github.com/BurntSushi/ripgrep (`Cargo.toml`, `crates/`, `crates/core/flags/config.rs`)
- https://github.com/sharkdp/bat (`Cargo.toml`, `assets/`, `src/`)
- https://github.com/helix-editor/nucleo
- https://github.com/gitui-org/gitui (`asyncgit/src/asyncjob/mod.rs`, `Cargo.toml`)
- https://github.com/ClementTsang/bottom (`Cargo.toml`, `schema/`)
- https://github.com/sxyazi/yazi (`Cargo.toml`, workspace tree)
- https://github.com/zellij-org/zellij (`zellij-server/Cargo.toml`, `zellij-tile/`)
- https://github.com/kdash-rs/kdash (`Cargo.toml`, `src/app/port_forward.rs`, `src/config.rs`, `src/event/events.rs`)
- https://github.com/sarub0b0/kubetui (`Cargo.toml`, `CLAUDE.md`, `src/`)
- https://k9scli.io/topics/plugins/ (k9s plugin format)
- Not retrieved (robots disallowed): github.com/derailed/k9s issues listing (another agent covers issues).
