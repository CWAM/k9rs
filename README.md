# k9rs

A Kubernetes terminal UI written in Rust: a ground-up rewrite of
[k9s](https://github.com/derailed/k9s) that keeps its keys
([with differences](docs/KEYBINDINGS.md#differences-from-k9s)) and config formats.

> Status: early (0.1.0, the first release). The features below work, mostly tested
> against an in-memory fake API server. k9rs is not yet at k9s parity; see
> [what is missing](docs/ROADMAP.md#current-status).

## Features

- **Watch-driven tables** for any kind, CRDs included, with built-in columns for
  63 common kinds (Flux CD and Argo CD included), custom columns from
  `views.yaml` and CPU/memory from metrics-server.
- **k9s-style commands and filters:** `:pods kube-system`, `-l app=web`,
  `@context`, regex filters with smart case, `!` inverse, `-f` fuzzy.
- **Drill-down, YAML and describe**: highlighted YAML and `kubectl describe`
  style descriptions for every kind (CRDs included), with search, copy and
  secret decoding.
- **Logs** for pods and workloads: time windows, previous, timestamps, JSON mode,
  level filter, per-source muting, marks, save.
- **Actions:** edit, delete, kill, scale, restart, rollback, cronjob
  trigger and suspend, cordon, drain, sanitizing completed and failed pods.
  RBAC-aware, and all gone in read-only mode.
- **Flux CD and Argo CD:** reconcile, suspend and resume Flux objects; refresh,
  sync and switch auto-sync of Argo CD Applications, each as one patch of the
  object, with no `flux` or `argocd` CLI (idea from
  [sofka](https://github.com/nklmilojevic/sofka)).
- **Between objects:** owners, "used by", a pod's node, a row's namespace.
- **Why and timeline:** `shift-y` explains why an object is unhealthy from its
  status, the objects around it and its warning events (Enter follows a `→`
  line); `shift-t` lists its state changes this session. Ideas from
  [sofka](https://github.com/nklmilojevic/sofka).
- **Shell, attach, node shell and port-forwards** (`:pf`) without `kubectl`,
  which remains an optional fallback.
- **Helm** releases (`:helm`), an **xray** tree (`:xray`), and **diffs** against
  last-applied or across namespaces and contexts (`:diff`).
- **Tabs and split panes**, each with its own views, namespace and filter
  (`alt-t`, `alt-v`, `alt-h`); `restore_tabs` reopens them.
- **k9s plugins, skins and aliases**, imported on first run.
- [**Scripting**](#scripting) without a terminal: a connection check, table
  snapshots as text, JSON or YAML, and `k9rs info`.
- **Opt-in TLS workarounds** for API servers the standard client cannot reach:
  X.509 v1 client certificates, servers that refuse resumed TLS sessions, and
  `tsh proxy kube`-style certificates ([TLS troubleshooting](#tls-troubleshooting)).
- An [**MCP server**](crates/k9rs-mcp/README.md) for AI assistants, read-only by
  default.

## Safety

- **Read-only** (`--readonly`, `readOnly` globally or per context, `:readonly`)
  removes every action that changes the cluster, and each one checks again right
  before it acts, so switching it on also stops an open dialog. The MCP server
  honours the same settings over `--allow-write`.
- **Typed names** confirm drains, node shells, helm uninstalls, dangerous
  plugins, multi-row deletes and deletes of namespaces, nodes, CRDs, persistent
  volumes and cluster roles and bindings.
- **Deletes are bound to the object you selected** (its UID): one recreated
  under the same name while a confirmation is open is left alone.
- **Secrets** are shown decoded only after `x`; until then the
  last-applied annotation, which repeats them, is hidden too, also in the
  editor; saving an edit leaves it on the Secret.
- **Files** that may hold credentials (saved logs, table dumps, drafts,
  `state.yaml`) are readable by you only.
- **Plugins** are programs you configure. Before a POSIX-style shell, `fish`,
  `csh`, PowerShell or `cmd` script receives a value from the cluster that
  contains shell syntax, k9rs asks
  ([details](docs/KEYBINDINGS.md#plugins-that-run-shell-scripts)).

## Install

Releases come from the [`cwam`](https://github.com/cwam) GitHub organization
([release page](https://github.com/cwam/k9rs/releases)). The packaging recipes
live in [packaging/](packaging/README.md); AUR, winget and Nix follow each release
and may lag behind it.

| Method | Command |
| --- | --- |
| Shell installer (Linux, macOS) | `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/cwam/k9rs/releases/latest/download/k9rs-installer.sh \| sh` |
| PowerShell installer (Windows) | `powershell -ExecutionPolicy Bypass -c "irm https://github.com/cwam/k9rs/releases/latest/download/k9rs-installer.ps1 \| iex"` |
| Homebrew | `brew install cwam/tap/k9rs` (tap: `cwam/homebrew-tap`) |
| apt (Debian, Ubuntu) ([once the repository is published](docs/PACKAGES.md)) | `sudo apt-get install k9rs` |
| dnf (Fedora, RHEL) ([once the repository is published](docs/PACKAGES.md)) | `sudo dnf install k9rs` |
| zypper (openSUSE) ([once the repository is published](docs/PACKAGES.md)) | `sudo zypper install k9rs` |
| pacman (Arch) ([once the repository is published](docs/PACKAGES.md)) | `sudo pacman -Syu k9rs` |
| apk (Alpine) ([once the repository is published](docs/PACKAGES.md)) | `apk add k9rs` |
| `cargo binstall` (prebuilt, no compile) | `cargo binstall k9rs` |
| `cargo install` (compiles) | `cargo install k9rs --locked` |
| Static binaries | `k9rs-<target>.tar.xz` or `.zip` from the release page; musl builds for Linux are fully static |
| Docker | build locally: `docker build -f packaging/Dockerfile -t k9rs .` |
| Nix | `nix build ./packaging/nix` (stub, see its README) |
| Arch Linux (AUR) | `k9rs-bin`, from [packaging/aur](packaging/aur/README.md) |
| Windows (winget) | `winget install cwam.k9rs` (once the manifest is accepted) |

Shell completions (`bash`, `zsh`, `fish`, `powershell`, `elvish`) and man pages
ship as release assets. From a checkout, `cargo xtask completions` and
`cargo xtask man` write them to `target/dist-assets/`.

Release archives and the Docker image carry the licences of the dependencies
in [THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md).

### From source

Needs Rust 1.95 or newer. From a checkout:

```sh
cargo install --path crates/k9rs --locked        # the TUI
cargo install --path crates/k9rs-mcp --locked    # optional: the MCP server
```

## Quick start

No cluster? Try it against the built-in fake API (your own config is not touched):

```sh
cargo xtask demo                  # add --churn --pods 5000 for a busier cluster
```

Supported Kubernetes versions: **1.32 to 1.37**
([ADR-0010](docs/adr/0010-kubernetes-version-support.md)). k9rs connects to
others too and says so in the status line.

With a cluster:

```sh
k9rs                              # current context; offers to import a k9s setup on first run
k9rs --context prod -n web        # pick context and namespace
k9rs -A -c deploy --readonly      # all namespaces, open deployments, no changes
k9rs config import                # (re)run the k9s import
```

Then `:help` inside the app. Kubeconfigs are chosen as by `kubectl`:
`--kubeconfig`, else `$KUBECONFIG`, else `~/.kube/config`. The one addition is
the `k9rs.kubeconfigs` setting, a list of files read **instead of
`~/.kube/config`** when neither of the first two is given. Files are merged in
order (the first `current-context` wins), and relative paths inside a file are
relative to it. In that list a broken file is skipped and shown under
`:warnings`, unless it is the first one or `~/.kube/config`. `k9rs --help`
lists all flags (`--refresh` sets the metrics poll interval; all else is watched).

## Scripting

These set up no terminal, write no state and only read from the cluster
([formats and exit codes](docs/adr/0015-headless-output-and-exit-codes.md)):

```sh
k9rs --check --context prod                      # exit 0 good, 1 cannot connect, 2 usage, 3 degraded
k9rs --snapshot text -c 'pods -A /crash'         # the table the UI would show
k9rs --snapshot json -c 'deploy web -l app=api'  # or yaml
k9rs info --offline                              # version, build, paths, kubeconfigs
```

The idea of these modes comes from [sofka](https://github.com/nklmilojevic/sofka)
(MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević).

## Keys

The essentials; the [full list](docs/KEYBINDINGS.md) covers every view.

| Key | Does |
|---|---|
| `:` / `/` | command / filter |
| `enter` / `esc` / `q` | drill down / back / back, quit at the top |
| `y` `d` `l` | YAML, describe, logs |
| `e` `ctrl-d` `s` | edit, delete, shell (or scale, per kind) |
| `shift-f` | port-forward |
| `u` / `shift-j` | what uses this / its owner |
| `alt-t` / `alt-v` / `alt-h` | new tab, split (on macOS, Option must be Meta) |
| `0`–`9` | all namespaces / favourite namespaces |

## Coming from k9s

On first run k9rs previews and copies your k9s config into its own directory
(`~/.config/k9rs` on Linux, `~/Library/Application Support/k9rs` on macOS). It
never writes to k9s files. The preview also lists the kubeconfigs
it found, unticked: ticking one puts its path into `k9rs.kubeconfigs`. Without a
k9s setup there is no preview. Skipping it (`q`) is remembered;
`k9rs config import` runs it later, and `--update` applies only what changed in
k9s since. A file the import replaces is kept beside it as `<name>.bak`.

| k9s | In k9rs |
|---|---|
| Skins, `aliases.yaml`, `plugins.yaml` and `plugins/` | Used |
| `views.yaml` | `columns` and `sortColumn` are used; `@namespace` keys are not, and `:warnings` says so |
| Per-context files in `clusters/<cluster>/<context>/` | `config.yaml`, `aliases.yaml`, `hotkeys.yaml` and `plugins.yaml` are used; an entry replaces the global one of the same name |
| `hotkeys.yaml`, `jumps.yaml` | Applied ([details](docs/KEYBINDINGS.md)) |
| Active namespace and view | Kept in `state.yaml`, per context |
| Pulses, popeye, benchmarks, image scans | `:pulses` is built in; popeye, benchmarks and image scans are not available |

The keys of `config.yaml` (`k9s:`) and of the per-context file:

| Setting | In k9rs |
|---|---|
| `readOnly`, `ui.enableMouse`, `ui.headless`, `ui.logoless`, `ui.skin`, `defaultView`, `shellPod`, `portForwardAddress`, context `readOnly`, `skin`, `portForwardAddress`, `namespace.favorites`, `namespace.lockFavorites`, `featureGates.nodeShell` | Used |
| `logger.tail`, `buffer`, `sinceSeconds`, `textWrap`, `disableAutoscroll`, `showTime`, `columnLock`, `logBufferSize` | Used. With `columnLock: false` (the default) new lines scroll a followed log back to its first column |
| context `proxy.address` | The API server is reached through it (`http://` or `socks5://`); an unusable address stops the connection |
| `noExitOnCtrlC` | Used; `:q` still quits |
| `thresholds` | `%CPU` and `%MEM` cells turn the warning or error colour of the skin |
| `screenDumpDir` | Saved logs go to `<dir>/<cluster>/<context>/`; default `<state dir>/screen-dumps` |
| `apiServerTimeout` | Limit on connecting and on waiting for each answer (watches and logs then run on) |
| `liveViewAutoRefresh` | YAML and describe views fetch their object again every `refreshRate` seconds |
| `refreshRate` | Only paces that refresh: k9rs watches instead of polling (`--refresh` sets the metrics interval) |
| `ui.crumbsless`, `ui.logo` and context `logo` (ASCII art, up to 7 lines), `ui.invert`, `ui.defaultsToFullScreen`, `ui.useFullGVRTitle` | Used. `invert` flips the HSL lightness (k9s uses Oklch) of a skin's RGB colours and of black, white and grey; other named or numbered terminal colours, which the built-in theme mostly uses, stay |
| `ui.reactive` | `config.yaml`, the companion files, skins and per-context configs are watched while running. Columns and sort (mixed-kind views included), keys and preset, mouse, frame rate, `noExitOnCtrlC`, the metrics interval and the `k9rs.kubeconfigs` list apply at once. Detail and log views already open keep what they were opened with, scrolling keys included: reopen them |
| `gpuVendors`, `disablePodCounting` | Used |
| context `view.active` | The view opened when `state.yaml` remembers none; `-c` wins at start |
| `ui.splashless`, `ui.noIcons`, `skipLatestRevCheck` | Nothing to switch off: k9rs has no splash screen, draws no emoji icons and never checks for releases. Setting them `false` adds none of these |
| `maxConnRetry` | Not supported (`:warnings` says so when it is not 5): k9rs does not quit when it loses the cluster |
| `imageScans` | Not supported (`:warnings` says so when enabled) |

k9rs-only settings go under `k9rs:` in `config.yaml`, for example
`restore_port_forwards: true` to restart saved forwards on connect,
`restore_tabs: true` to remember tabs and panes per context, `fps`,
`metrics_interval_secs`, `logs: {json_pretty: true}`,
`keymap: vim`, `debug: {image: …}` for debug containers,
`allowReadOnlyOverride: true` to let `:readonly off` lift a configured
`readOnly`, and `sync_kubectl_context` (which **modifies your kubeconfig**, as
does renaming a context with `r` in `:ctx`, after asking).

A per-context `config.yaml` may have a `k9rs:` section too. Its one key today
is `tls`, with `allow_v1_client_cert`, `no_tls_resumption` and
`trust_exact_server_cert`, all `false` by default
([TLS troubleshooting](#tls-troubleshooting)):

```yaml
# clusters/<cluster>/<context>/config.yaml
k9s:
  readOnly: true
k9rs:
  tls:
    no_tls_resumption: true
```

## Files and environment

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Config (`config.yaml`, skins, …) | `~/.config/k9rs` | `~/Library/Application Support/k9rs` | `%LOCALAPPDATA%\k9rs` |
| State (`state.yaml`, screen dumps, drafts) | `~/.local/state/k9rs` | `~/.local/state/k9rs` | `%LOCALAPPDATA%\k9rs` |
| Log file | `k9rs.log` in the state directory | same | same |

`XDG_CONFIG_HOME` and `XDG_STATE_HOME` move them. `--log-file` names another
log file. Look there first when a cluster does not connect.

| Variable | Does |
| --- | --- |
| `K9RS_CONFIG_DIR`, `K9RS_STATE_DIR` | use this config or state directory (absolute path) |
| `K9RS_LOG` | log filter, such as `debug` or `k9rs_kube=trace` (default `info`) |
| `K9RS_PROFILE` | non-empty: log timings of the data pipeline ([performance](docs/performance.md)) |
| `K9RS_READ_ONLY` | `true` or `false`, over `readOnly` in `config.yaml` |
| `K9RS_ALLOW_READONLY_OVERRIDE` | `1` lets `:readonly off` lift a configured `readOnly` |
| `K9RS_SKIN`, `K9RS_KEYMAP` | the skin; `k9s`, `vim` or `emacs` |
| `K9RS_FPS`, `K9RS_METRICS_INTERVAL_SECS`, `K9RS_REFRESH_RATE` | as `fps`, `metrics_interval_secs` and `refreshRate` |
| `K9RS_SYNC_KUBECTL_CONTEXT` | `true`: as `sync_kubectl_context`, which modifies your kubeconfig |
| `KUBECONFIG` | see [Quick start](#quick-start) |

Command-line flags win over variables, and variables over `config.yaml`.

## TLS troubleshooting

Some clusters that `kubectl` reaches need a workaround in k9rs, which uses
rustls. Each one is off by default, is never switched on by itself, and
weakens a check, so turn on only the one a cluster needs, for its context if
you can. When any is on, the status line names it after connecting and the
log says so. `k9rs-mcp` takes the same flags and reads the same files. The
ideas come from [sofka](https://github.com/nklmilojevic/sofka).
[ADR-0016](docs/adr/0016-tls-workarounds.md) has the details.

- **"the client certificate of this context is X.509 v1"** (kubeconfigs from
  older MicroK8s and some hand-made CAs).
  - Switch: `--allow-v1-client-cert`, or `allow_v1_client_cert: true` under
    the context's `k9rs: tls:`.
  - Trade-off: v1 certificates carry no extensions, so nothing in the
    certificate limits what its key may be used for. k9rs accepts only one
    without extensions whose key matches the private key, and only from
    `client-certificate(-data)` in the kubeconfig, never from an exec plugin.
- **The first requests work, then `401 Unauthorized`**, although the same
  credentials work with `kubectl` (seen on AKS with client certificates). k9rs
  shows a hint naming the switch at the first 401.
  - Switch: `--no-tls-resumption`, or `no_tls_resumption: true`.
  - Trade-off: every connection makes a full TLS handshake, which is slower;
    nothing is verified less.
- **`CaUsedAsEndEntity` or `UnknownIssuer` when the kubeconfig's CA is the
  server's own certificate** (`tsh proxy kube` and some local proxies).
  - Switch: `trust_exact_server_cert: true` for the context (no flag).
  - Trade-off: after standard verification fails for one of those two reasons,
    a certificate that is byte for byte one of the kubeconfig's CA certificates
    is accepted. It must still be in its validity period, carry no name
    constraints or unknown critical extensions, allow server authentication and
    name the host. It changes nothing with `insecure-skip-tls-verify` or without
    a `certificate-authority`.

## Docs

| Doc | What it is |
|---|---|
| [docs/KEYBINDINGS.md](docs/KEYBINDINGS.md) | All keys and commands |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Crate graph, data flow, where features live |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Checks, testing, PR checklist |
| [docs/BACKLOG.md](docs/BACKLOG.md) | Open bugs and gaps from the build so far |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Status and plan |
| [docs/performance.md](docs/performance.md) | Scale numbers against the fake API, and the CI guard |
| [docs/benchmark.md](docs/benchmark.md) | k9s, k9rs and sofka on the same KWOK cluster |
| [docs/PACKAGES.md](docs/PACKAGES.md) | Signed apt, rpm, pacman and apk repositories (not published yet) |
| [docs/adr/](docs/adr/) | Architecture decisions |

## License

Dual-licensed under the [Unlicense](UNLICENSE) or [MIT](LICENSE-MIT), at your
option (same as ripgrep), except for the parts derived from Apache-2.0 projects,
which stay [Apache-2.0](LICENSE-APACHE) and are listed in [NOTICE](NOTICE). See
[COPYING](COPYING) and [ADR-0009](docs/adr/0009-license.md).

## Credits and sources

- **Authorship:** k9rs was written by Claude, Anthropic's AI model, at the direction of
  the maintainer: Claude Opus planned the work, merged it and reviewed it, and most of
  the code and tests were written by Claude Sonnet sub-agents (some early research by
  Claude Haiku). Every commit is authored as `Claude <noreply@anthropic.com>`.
- [k9s](https://github.com/derailed/k9s) (Apache-2.0) is the model for the design
  and the behaviour: views, columns, keys and configuration formats. The built-in
  columns and the functions that fill them are ported from its Go renderers, and
  its sample skins and plugins are vendored as test data.
- [kubectl](https://github.com/kubernetes/kubectl) (Apache-2.0): the `describe`
  layout is derived from its describers; edit, drain, debug profiles and copy
  follow its behaviour. Ages are formatted as
  [apimachinery](https://github.com/kubernetes/apimachinery) does (ported).
- [ripgrep](https://github.com/BurntSushi/ripgrep) and
  [bat](https://github.com/sharkdp/bat): smart-case filtering, the licensing
  scheme, syntax highlighting and diff gutters follow their patterns. No code of
  theirs is copied.
- [sofka](https://github.com/nklmilojevic/sofka) (MIT OR Apache-2.0, Copyright (c)
  2026 Nikola Milojević), another k9s-style TUI in Rust, gave the ideas for the Flux
  CD and Argo CD actions, the why and timeline views, the headless `--check` and
  `--snapshot` modes, the TLS workarounds, the Linux package repositories and the
  three-way [benchmark](docs/benchmark.md). No code of sofka's is copied; the files
  that follow one of its ideas say so in a comment.
- [kube-rs](https://github.com/kube-rs/kube) (Apache-2.0): the TLS client stack in
  `k9rs-kube/src/tls/builder.rs` is adapted from kube-client 5.3
  ([crates/k9rs-kube/NOTICE](crates/k9rs-kube/NOTICE)).
- Lens and other Kubernetes tools inspired features; see
  [the comparison](docs/research/lens-and-competitors.md).
- Test and development files from
  [metrics-server](https://github.com/kubernetes-sigs/metrics-server) and the
  [Kubernetes API](https://github.com/kubernetes/api), and the syntax definitions
  bundled with [syntect](https://github.com/trishume/syntect)
  ([THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md)).
