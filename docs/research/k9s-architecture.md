# k9s architecture analysis (for the k9rs Rust rewrite)

Source: a shallow clone of derailed/k9s, commit 8aff312 (go 1.26, client-go v0.37, helm v3.22, `derailed/tview` v0.8.5 and `derailed/tcell` v2.3.1-rc.4 forks). About 311 non-test Go files and 50.6k LOC under `internal/`. Tests are 221 files and about 25k LOC. All paths below are relative to the repo root.

---

## 1. Overview & entrypoint flow

`main.go` (46 lines) only forces klog off (`flag.Set("logtostderr","false")`, `v=-10`) and calls `cmd.Execute()`. `cmd/` is small (`root.go` 448, `info.go`, `version.go`) and uses cobra.

**Startup sequence (`cmd/root.go:run`)**
1. `config.InitLocs()` resolves XDG or `K9S_CONFIG_DIR` paths. `config.InitLogLoc()` already ran in `init()`.
2. Open the log file and redirect `os.Stderr` to it, because exec-credential plugins would otherwise paint over the TUI. Install a `slog` `tint` handler and a `recover()` that prints "Boom!!".
3. `loadConfiguration()` builds `client.NewConfig(k8sFlags)`, then `config.NewConfig`, then `client.InitConnection`. It calls `k9sCfg.Load(AppConfigFile)`, `K9s.Override(k9sFlags)` and `Refine(...)`. It checks connectivity (`CheckConnectivity`, `ConnectionOK`) and saves the config back to disk. Errors are collected with `errors.Join` and only logged.
4. `view.NewApp(cfg)`, then `app.Init(version, refreshRate)`, then `app.Run()`.
   - `view/app.go` `Init` starts the factory, the command interpreter, the cluster-info updater (`go a.clusterUpdater`, 15 s), `vul.ImgScanner.Init` in a goroutine, and the flash watcher.
   - It also starts config watchers (fsnotify) and the splash screen. The first view is `pods`, or `ctx` when there is no context, or the `-c` / `defaultView` value.

**Subcommands:** `k9s version [-s]`, `k9s info` (prints all config, log, skin, dump and benchmark paths).

**Flags**

| Group | Flags |
|---|---|
| k9s | `-r/--refresh` (float secs, default 2.0), `-l/--logLevel`, `--logFile`, `--headless`, `--logoless`, `--crumbsless`, `--splashless`, `--invert`, `-A/--all-namespaces`, `-c/--command`, `--readonly`, `--write`, `--screen-dump-dir` |
| k8s (cli-runtime `ConfigFlags`) | `--kubeconfig`, `--request-timeout`, `--context`, `--cluster`, `--user`, `-n/--namespace`, `--as`, `--as-group`, `--insecure-skip-tls-verify`, `--certificate-authority`, `--client-key`, `--client-certificate`, `--token` |

Shell completion is registered for `--context`, `--cluster`, `--user` and `--namespace`, and namespace completion queries the live cluster.

**Env vars:** `K9S_CONFIG_DIR`, `K9S_LOGS_DIR`, `K9S_SKIN`, `K9S_EDITOR` (then `KUBE_EDITOR`, `EDITOR`), `K9S_DEFAULT_PF_ADDRESS`, `K9S_FEATURE_GATE_NODE_SHELL`, `K9S_CLIPBOARD=auto|native|osc52`, `K9S_OSC52_MAX`, `KUBECONFIG`, `KUBECACHEDIR`, `HELM_DRIVER`, `KUBECTL_PORT_FORWARD_WEBSOCKETS`, plus `XDG_*`.

---

## 2. Package map

LOC is non-test only.

| Package | LOC | Purpose / key types | Imports (internal) |
|---|---|---|---|
| `client` | 2089 | `GVR` (interned string-backed type, `gvrs.go` has ~55 well-known GVR vars), `Connection` interface, `APIClient` (cached clients, SAR `CanI` cache), `Config` (kubeconfig wrapper), `MetricsServer`. | slogs |
| `config` | 4580 | `Config`/`K9s`, `Flags`, `Plugins`, `HotKeys`, `Aliases`, `CustomView`/`ViewSetting`, `CustomJumps`, `Styles` (skins, 108 yaml fields), `Benchmarks`, `ImageScans`, `Logger`, `ShellPod`, `Threshold`. `config/data` is per-context config, `config/json` is embedded JSON-schema validation. | client, slogs, **view/cmd** |
| `dao` | 7579 | Data access: `Accessor`, `Factory`, `Getter`, `Lister`, plus about 15 capability interfaces (`types.go`). Per-kind DAOs (pod, node, dp, ds, sts, cronjob, helm, rbac, …). `Meta` registry (`registry.go`), `Alias`, `Recorder` (pulse series), log streaming (`LogOptions`, `LogItem(s)`). | client, config, port, **render**, vul, watch |
| `render` | 6748 | Row renderers (50 files) turning `runtime.Object` into `model1.Row`. `Base`, `Generic`, custom columns (`cust_col(s).go`), plus `render/helm`. | client, config, model1, vul |
| `model1` | 1824 | **Tabular data model**: `TableData`, `Header`/`HeaderColumn`, `Row`, `RowEvent` (add/update/delete/unchanged), `Delta`, `Renderer` interface, sorting/filtering. | client, config |
| `model` | 4139 | **UI-facing models** (observable, listener-based): `Table`, `Tree`, `Log`, `Pulse`, `Describe`/`YAML`/`Values`, `ClusterInfo`, `CmdBuff`, `Flash`, `History`, `Stack`, `MenuHint`. Also the **`Registry`** map GVR → {DAO, Renderer, TreeRenderer}. | dao, render, xray, model1, health, config, **view/cmd** |
| `view` | 14377 | All screens, 111 files: `App`, `Browser` (generic table view), per-kind views, extenders, `Command` interpreter, `Pulse`, `Xray`, `Log`, dialogs. `view/cmd` is the `:` command parser. | nearly everything |
| `ui` | 4690 | Widgets over tview: `Table`, `Tree`, `Prompt`, `Menu`, `Crumbs`, `Flash`, `Pages`, `Splash`, key/action tables (`KeyActions`), `ui/dialog/*`, skin and config watchers. | dao, model, model1, render, config |
| `watch` | 547 | `Factory`: dynamic shared informer factories per namespace, port-forwarders registry. | client, port |
| `xray` | 1529 | Tree renderers (`TreeNode`, `NodeSpec`) for pod, svc, dp, ds, sts, rs, sa, ns, container. | dao, render |
| `vul` | 694 | Image vulnerability scanning via **embedded grype + syft** libraries (`imageScanner`, `Scan`, `Tally`, `Score`). | config |
| `perf` | 157 | HTTP benchmarks via `rakyll/hey` `requester.Work`. | client, config |
| `port` | 491 | Port-forward spec parsing: `PFAnn` (annotation `k9scli.io/*-port-forwards`), `ContainerPortSpecs`, `PortTunnel`. | slogs |
| `health` | 105 | `Check`/`Vital`/`Level` counters for Pulses (a `runtime.Object`, so it can flow through the model pipeline). | client |
| `tchart` | 700 | Terminal charts: `Gauge`, `SparkLine`, `DotMatrix`, `Component`. | none |
| `slogs` | 242 | Just string constants for slog keys (`slogs.Error`, `slogs.GVR`, …). | none |
| `color` | 84 | ANSI colorizer for non-TUI output (logo, `info`). | none |
| root `internal` | ~300 | `keys.go` (context keys `KeyFactory`, `KeyLabels`, `KeyFields`, `KeyWithMetrics`, …), `helpers.go` (`IsLabelSelector`, `IsFuzzySelector`, `IsInverseSelector`), `pool.go` (`WorkerPool`). | view/cmd |

**Odd ones**
- **`model` vs `model1`** are not duplicates. `model1` is the passive tabular data (rows, headers, deltas). `model` is the active observable layer (tickers, listeners). The naming is just historical. `model/registry.go:15` carries `// BOZO!! Break up deps and merge into single registrar.`
- **Layering inversions:** `dao → render` (DAO builds `render.PodWithMetrics`, and calls `render.PodStatus` in `dao/pod.go:633`). `render → vul`. `config → view/cmd`. `model → view/cmd` and `model → xray`. `internal → view/cmd`.
- **`pool`:** `WorkerPool` exists twice, in `internal/pool.go` and `internal/model1/pool.go`. The two are byte-identical except for the package name and a constant. The `model1` copy has no callers.
- **`slogs`** is only key constants. **`perf`** is one file wrapping `hey`. **`health`** is a trivially small check-counter type.
- **No Popeye.** The README documents `:popeye` and a `spinach.yml`, but there is no code for it (`grep -ri popeye internal` finds only a test fixture). The README is stale.
- `internal/view` has 111 files because of per-kind views and the "extender" mixins.

---

## 3. Core abstractions & data flow

```
kube-apiserver ──(a) dynamic informers──► watch.Factory (client-go DynamicSharedInformerFactory per ns)
              └─(b) REST "Accept: as=Table" ► dao.Table / dao.Generic (server-side columns)
                          │
              dao.Accessor.List(ctx, ns) → []runtime.Object   (+ metrics merge, e.g. PodWithMetrics)
                          ▼
   model.Table.updater()  — ticker (refreshRate, default 2s, 300ms first tick), exp-backoff, `inUpdate` CAS drop
        └ reconcile(): meta := Registry[gvr]; t.data.Render(ctx, meta.Renderer, oo)
                          ▼
   model1.TableData.Render → Hydrate / GenericHydrate → Renderer.Render(o, ns, *Row)  → Rows
        → TableData.Update(rows): diff vs previous → RowEvent{Kind: add/update/delete/unchanged, Deltas}
                          ▼
   TableListener.TableDataChanged(*TableData)  → ui.Table.Update → tview cell paint (QueueUpdateDraw)
```

**Key types and interfaces**
- **`client.GVR`** (`client/gvrs.go`) is the universal resource key. Aliases and the registry are all keyed on `*GVR`. K9s-synthetic "resources" (`workloads`, `containers`, `contexts`, `pulses`, `xrays`, `portforwards`, `screendumps`, `benchmarks`, `aliases`, `references`, `scans`, `dirs`) are fake GVRs without a group.
- **`client.Connection`** (`client/types.go`) has about 25 methods: `Dial`, `DialLogs`, `DynDial`, `MXDial`, `CachedDiscovery`, `RestConfig`, `SwitchContext`, `HasMetrics`, `ValidNamespaceNames`, `ServerVersion`, `CheckConnectivity`, and `CanI` (via `Authorizer`). `CanI` uses `SelfSubjectAccessReview` with a cache keyed by `ns/gvr/name/verbs`.
- **`dao.Accessor`** = `Lister` + `Getter` + `Init(Factory, *GVR)` + `GVR()` + `SetIncludeObject`. `dao.Factory` is `Client()`, `Get`, `List`, `ForResource`, `CanForResource`, `WaitForCacheSync`, `Forwarders()`. `watch.Factory` implements it.
- **Capability interfaces** (`dao/types.go`): `Describer`, `Loggable`, `Scalable`, `ReplicasGetter`, `Nuker`, `Restartable`, `Runnable`, `Logger`, `ContainsPodSpec` (SetImages), `NodeMaintainer` (cordon/drain), `Sanitizer`, `Valuer`, `ImageLister`, `Controller`, `Switchable`. The view layer type-asserts for these.
- **`dao.AccessorFor`** (`dao/accessor.go`) is a hand-written map of about 22 GVRs to DAOs. Anything else falls back to `Scaler` (generic).
- **`dao.Meta` / `MetaAccess`** (`dao/registry.go`, a global) holds `ResourceMetas` (`*GVR → *metav1.APIResource`). It is built by `loadK9s` (synthetic kinds), `loadPreferred` (discovery, cached on disk via `KUBECACHEDIR`) and `loadCRDs`. `Lookup(cmd)` resolves a typed `:command` to a GVR through names, short names, aliases and singulars.
- **`model1.Renderer`**: `Header(ns)`, `Render(o any, ns, *Row)`, `ColorerFunc()`, `IsGeneric()`, `SetViewSetting(*ViewSetting)`, `Healthy(ctx, o)`.
  - **Generic** renderers consume the server-side `metav1.Table` (`GenericHydrate`). That is how every CRD and every un-customised built-in gets columns for free, including `additionalPrinterColumns`.
  - **Typed** renderers (about 40) hand-map a struct to columns.
- **`model.ResourceMeta`** = `{DAO, Renderer, TreeRenderer}`. `model.Registry` is a global map of about 39 entries. Resources not in it use `Generic` + `dao.Table`.
- **View layer:** `view.ResourceViewer` is the screen contract (`Init`, `Start`, `Stop`, `GetTable`, `SetBindKeysFn`, `SetEnvFn`, …). `view.Browser` is the generic table screen. `view/registrar.go` maps GVR → `MetaViewer{viewerFn, enterFn}`, with `customViewers` loaded from plugins. `ui.KeyActions` maps `tcell.Key → KeyAction{Description, Action, Visible, Shared, Opts{Dangerous}}`.
- **Extenders** (decorator chain): e.g. `view/sts.go:NewStatefulSet` does `NewPortForwardExtender(NewVulnerabilityExtender(NewRestartExtender(NewScaleExtender(NewImageExtender(NewOwnerExtender(NewLogsExtender(NewBrowser(gvr)...)))))))`. Each extender adds key actions via `SetBindKeysFn`.

**Two data paths:** typed DAOs read from informer listers (`Factory.List`), so refresh is cheap and there are no extra API calls. Generic DAOs (`dao/table.go`, `dao/generic.go`) do a direct REST list with the `as=Table` Accept header on every tick, with no informer cache. The Pulse/cluster-info paths and metrics (`MetricsServer.Fetch*`) are polled separately.

---

## 4. Complete feature inventory

### 4.1 Resource views and special renderers

**Typed renderers (`internal/render`)**

| Group | Files |
|---|---|
| Workloads | `pod.go` (717 LOC, with `PodWithMetrics`), `container.go`, `dp.go`, `ds.go`, `sts.go`, `rs.go`, `job.go`, `cronjob.go`, `hpa.go`, `workload.go` |
| Config / storage | `cm.go`, `secret.go`, `pv.go`, `pvc.go`, `sc.go` |
| Network | `svc.go`, `ep.go`, `eps.go`, `np.go` |
| Cluster | `node.go` (354), `ns.go`, `crd.go`, `ev.go`, `pdb.go` |
| RBAC | `cr.go`, `crb.go`, `ro.go`, `rob.go`, `sa.go`, `rbac.go` (rules), `policy.go`, `subject.go` |
| K9s synthetic | `context.go`, `alias.go`, `reference.go`, `portforward.go`, `screen_dump.go`, `benchmark.go`, `img_scan.go`, `dir.go`, `section.go` |
| Helm | `render/helm/chart.go`, `render/helm/history.go` |
| Generic | `generic.go` (any kind via server Table), `table.go` |

**Custom views in `internal/view`** (beyond the generic `Browser`)

| Area | Files |
|---|---|
| Core | `pod.go`, `container.go`, `node.go`, `ns.go`, `svc.go`, `cm.go`, `secret.go`, `sa.go`, `pvc.go`, `priorityclass.go`, `event.go`, `crd.go`, `context.go` |
| Apps / batch | `dp.go`, `ds.go`, `sts.go`, `rs.go`, `job.go`, `cronjob.go`, `workload.go` |
| RBAC | `rbac.go` (`:can u:/g:/s:` form, via `view/cmd`'s `rbacRX`), `user.go`, `group.go`, `policy.go` (rules view reached by `enterFn: showRules`) |
| Helm | `helm_chart.go`, `helm_history.go` (rollback) |
| K9s | `alias.go`, `reference.go` ("UsedBy"), `pf.go`, `screen_dump.go`, `benchmark.go`, `img_scan.go`, `dir.go`, `pulse.go`, `xray.go`, `help.go`, `cow.go` |
| Shared screens | `log.go` + `logger.go`, `live_view.go` (yaml/describe), `details.go`, `picker.go` |

### 4.2 Actions (key → feature)

- **Global:**
  - `?` help.
  - `Ctrl-A` alias list.
  - `:` command, `/` filter.
  - `[` back, `]` forward, `-` last view.
  - `Ctrl-E` toggle header, `Ctrl-G` toggle crumbs.
  - `Ctrl-C` and `q` quit.
- **Table (`view/table.go`, `browser.go`):**
  - `Space` mark, `Ctrl-Space` mark range, `Ctrl-\` clear marks.
  - `Ctrl-S` save table to a file in the screen-dump dir.
  - `Ctrl-Z` toggle faults, `Ctrl-W` wide.
  - `Shift-N/A/S/O` sort, plus shift-arrow column move.
  - `c` copy name, `n` copy namespace.
  - `y` YAML, `d` describe, `e` edit, `Ctrl-D` delete (with propagation / force dialog), `Ctrl-R` refresh.
  - `w` warp to namespace, number keys switch to favourite namespaces, `0` is all.
- **Pod:** `l`/`p` logs and previous logs, `s` shell, `a` attach, `Shift-F` port-forward, `f` show forwards, `t` transfer (cp upload/download, `ui/dialog/transfer.go`), `Ctrl-K` kill (delete now), `o` show node, `Z` sanitize (delete all failed pods in the namespace, `dao/pod.go:615`), `Shift-J` jump to owner, `Shift-I` set image (also dp/ds/sts/container), `v` vulnerabilities (`vul_extender.go`).
- **Controllers (deploy/ds/sts):** `s` scale, `r` restart (rollout via patch), `z` show ReplicaSets (deploy), `Shift-I` set image, `Enter` shows pods. **ReplicaSet:** `Ctrl-L` rollback.
- **CronJob:** `t` trigger, `s` suspend/resume. **Job:** logs.
- **Node:** `s` node shell, `u` cordon/uncordon, `r` drain (dialog: grace period, timeout, force, ignore-DaemonSets, delete-emptyDir, disable-eviction). Uses `kubectl/pkg/drain`.
- **Secret:** `x` decode (`model/yaml.go` `EncDecResourceViewer`, `Toggle`). **ConfigMap, Secret, SA, PVC, PriorityClass:** `u` UsedBy (`dao/reference.go` scans the workload kinds).
- **Namespace:** `u` use. **Context:** `Enter` switches, `r` rename, `Ctrl-D` delete.
- **Service / port-forward:** `b` benchmark run/stop (hey). **Port-forward view:** `Enter` shows benchmark results, `Ctrl-D` stop.
- **Helm:** `r` on a chart shows release history, `v` values, `r` in history rolls back; diff is via plugin.
- **Image scan:** `v` show vulns, sort by severity, library, fixed-in.
- **Dir:** `a` apply, `d` delete, `e` edit on local YAML files via `kubectl` (`:dir path`).
- **Plugins** can add or override any of the above.

### 4.3 Special screens

- **Pulses (`:pulse`, `:pu`, `:hz`):** a dashboard of `tchart.SparkLine`/`Gauge` per GVR plus cluster metrics. `model.PulseHealth` polls each of `PulseGVRs` every 10 s (`pulseRate`) and computes pass/fail counts through `health.Check`. `dao.Recorder` records cluster CPU/mem series every 1 min.
- **XRay (`:xray pods|svc|dp|ds|sts|rs`):** a tree of resource relationships (workload → pods → containers, svc → endpoints/pods, SA, etc.), with filter, describe, logs, shell, edit and delete. Allowed kinds are in `view/command.go` `allowedCmds` (pod, svc, dp, ds, sts, rs only).
- **Workloads (`:wk`)** is a combined view of Deployments, StatefulSets, DaemonSets, CronJobs and so on (`dao/workload.go` `resList`).
- **References / UsedBy**, **Aliases**, **Contexts**, **Help**, **Cow** (`:cow` Easter egg).
- **Benchmarks** (`perf`, `hey`): per-service or per-port-forward HTTP load test. Config is in `benchmarks.yaml` (concurrency, requests, method, host, path, body, headers, auth, http2). Results are stored under `AppBenchmarksDir` as `ns_name_ts.txt`.
- **Vulnerability scanning (`vul`):** in-process syft + grype (the DB is downloaded on first use). Images are enqueued by namespace and label includes/excludes (`imageScans.exclusions`). The scan score is shown in the pod/container VS column.
- **Screen dumps** (`:sd`) save the current table to disk. **Node shell:** launches a privileged shell pod (`ShellPod` config, feature gate `nodeShell`). **FastForwards** are annotation-based auto port-forwards.
- **Port-forward** is native (client-go SPDY or websockets), with a dialog and a registry in `watch.Forwarders`.

### 4.4 Command mode, filters, navigation

- **`:cmd`** resolves `ctx`/`context`, `ns`/`namespace`, `dir`/`d`/`ls`, `q`/`quit`/`exit`/`qa`/`q!`, `h`/`help`, `a`/`alias`, `x`/`xray`, `can u:name`, `cow`, plus any GVR, short name, alias or CRD name (`dao/registry.go` `Meta.Lookup`). Inline args: `:pod kube-system`, `:pod /regex`, `:pod -f fuzzy`, `:pod app=x,env=y` (label selector), `:pod @ctx`, `:ctx name`.
- **`/filter`:** regex (`a|b`), inverse (`!regex`), label selector (`-l k=v`, with `in`/`notin`/`!=`), fuzzy (`-f term`). Filters are applied in `model1/table_data.go` (`rxFilter`, `fuzzyFilter`). Log filtering is regex or fuzzy plus inverse in `model/log.go` and `dao/log_items.go`. `LiveView` also has `n`/`N` next/prev match.
- **Aliases:** `aliases.yaml` plus shortnames from discovery. **Hotkeys:** `hotkeys.yaml` binds a key to a `:command`.
- **Namespaces:** favourites (`namespace.favorites`) on number keys, `lockFavorites`, active namespace is remembered per context.
- **Read-only mode:** `readOnly` in config (or per context), `--readonly`/`--write`. It hides `bindDangerousKeys` and edit/delete and disables plugins marked `dangerous`.

### 4.5 Logs

`view/log.go`, `model/log.go`, `dao/pod.go` `tailLogs`/`readLogs`.
- Options (`dao.LogOptions`): container, all containers, previous, head, tail lines, since-seconds, timestamps, `MultiPods` (controllers aggregate their pods' logs, colored per pod from `podPalette`).
- Time ranges are bound to the `0`–`6` keys: tail, head, 1m, 5m, 15m, 30m, 1h.
- Toggles: `s` autoscroll, `w` wrap, `t` timestamp, `Shift-L` column lock, `f` fullscreen, `m` mark, `Shift-C` clear, `Ctrl-S` save, `c` copy, container picker when a pod has several containers.
- Buffering: a flush ticker (`defaultFlushTimeout = 50ms`) and a bounded channel (`logBufferSize`, default 50). Retry uses exponential back-off with `MaxElapsedTime = 0`. Streaming goroutines are created in `dao/pod.go:366,468`.

### 4.6 Plugins, jumps, custom views

- **Plugins** (`config/plugin.go`): `shortCut`, `description`, `scopes`, `command`, `args`, `background`, `confirm`, `dangerous`, `override`, `overwriteOutput`, `pipes`, `inputs[]` (types string, number, bool, dropdown). Env vars exposed to commands: `$NAMESPACE`, `$NAME`, `$CONTEXT`, `$CLUSTER`, `$USER`, `$GROUPS`, `$FILTER`, `$POD`, `$RESOURCE_NAME`, `$KUBECONFIG`, `$COL-<COLUMN>` (any column of the selected row), and `$INPUT_<NAME>`. The `plugins/` dir ships 50+ community plugins (flux, argocd, stern, dive, debug-container, helm-diff, …).
- **Custom views** (`views.yaml`): per-GVR `columns: [NAME, "LABELS:metadata.labels|T"]` and `sortColumn: AGE:desc`. A JSONPath-like expression plus `T`/`N`/`W`/`S` attributes (`render/cust_cols.go`, `cust_col.go`). The `gojq` dependency is used here.
- **Jumps** (`jumps.yaml`): custom Enter-key navigation `targetGVR` + `labelSelector` + `fieldSelector` + `targetNamespace` with Go templates (`{{.metadata.namespace}}`).
- **Skins:** 44 bundled skin YAMLs in `skins/`, hot-reloaded. `--invert` and `ui.invert` do an Oklch lightness inversion.
- **Other:** CRD support (generic + discovery, `crd.go` view, deprecated GVRs filtered, `deprecatedGVRs`), Helm (via the helm SDK: charts, history, values, rollback, delete), clipboard (native + OSC52), mouse optional, GPU vendor columns (`gpuVendors`: nvidia, amd, intel, extendable), metrics (CPU/MEM with `%` against requests/limits, via metrics-server), thresholds (CPU/mem warn/critical).

---

## 5. Configuration surface

**Locations** (via `adrg/xdg`, or all in `$K9S_CONFIG_DIR`):

| Artifact | Path |
|---|---|
| Main config | `$XDG_CONFIG_HOME/k9s/config.yaml` (macOS `~/Library/Application Support/k9s`, Windows `%LOCALAPPDATA%\k9s`) |
| Aliases, hotkeys, plugins, views, jumps | `$XDG_CONFIG_HOME/k9s/{aliases,hotkeys,plugins,views,jumps}.yaml` |
| Skins | `$XDG_CONFIG_HOME/k9s/skins/<name>.yaml` |
| Extra plugin dirs | `$XDG_CONFIG_HOME/k9s/plugins/`, `$XDG_DATA_HOME/k9s/plugins/`, `$XDG_DATA_DIRS/k9s/plugins/` |
| Per-context config | `$XDG_DATA_HOME/k9s/clusters/<cluster>/<context>/config.yaml`, and `…/aliases.yaml` per context |
| Logs | `$XDG_STATE_HOME/k9s/k9s.log` (or `$K9S_LOGS_DIR`; with `K9S_CONFIG_DIR` set, a temp dir) |
| Dumps, benchmarks | `$XDG_STATE_HOME/k9s/{screen-dumps,benchmarks}` |

Each file is validated against an embedded JSON schema in `config/json/schemas/` (`k9s`, `context`, `aliases`, `hotkeys`, `jumps`, `plugin`, `plugins`, `plugin-multi`, `skin`, `views`). Validation failures are only logged as warnings.

**`config.yaml` → `k9s:`** fields (`config/k9s.go:38-54`): `liveViewAutoRefresh`, `gpuVendors{}`, `screenDumpDir`, `refreshRate` (min 2.0), `apiServerTimeout`, `maxConnRetry`, `readOnly`, `noExitOnCtrlC`, `portForwardAddress`, `skipLatestRevCheck`, `disablePodCounting`, `defaultView`, and:
- `ui{enableMouse, headless, logoless, crumbsless, splashless, reactive, noIcons, invert, skin, logo, defaultsToFullScreen, useFullGVRTitle}`
- `shellPod{image, command, args, namespace, limits, labels, imagePullSecrets, imagePullPolicy, tty, hostPathVolume[]}`
- `imageScans{enable, exclusions{namespaces[], labels{}}}`
- `logger{tail, buffer, sinceSeconds, textWrap, disableAutoscroll, columnLock, showTime, logBufferSize}`
- `thresholds{cpu|memory: {critical, warn}}`

**Per-context** (`config/data/context.go`): `cluster`, `readOnly`, `skin`, `logo`, `namespace{active, lockFavorites, favorites[]}`, `view{active}`, `featureGates{nodeShell}`, `proxy{address}`. Per-cluster skins and readOnly override global ones.

**`aliases.yaml`:** `aliases: {dp: deployments, sec: v1/secrets}`. **`hotkeys.yaml`:** `hotKeys: {name: {shortCut, description, command, override, keepHistory}}`. **`views.yaml`:** `views: {"v1/pods": {columns: [...], sortColumn: "AGE:desc"}}`. **`benchmarks.yaml`:** `benchmarks: {defaults: {concurrency, requests}, containers: {ns/pod:container: {concurrency, requests, auth{user,password}, http{method, host, path, http2, body, headers}}}}`. The `K9s.Override(flags)` / `Refine(...)` step merges CLI flags over file config.

**Skin schema** (`config/styles.go`, 108 yaml keys): `body`, `prompt`, `help`, `frame{border, menu, crumbs, status, title}`, `info`, `dialog`, `views{table{header, cursor…}, xray, charts{defaultDialColors, defaultChartColors, resourceColors}, yaml, picker, logs{indicator}}`. Colors are named, `#rrggbb`, or `default`.

---

## 6. Redundancy & code smells (worth not carrying over)

1. **Per-resource renderer boilerplate.** Of 50 `render/*.go` files, 41 define `Header()`, 40 define `Render()`, and 39 embed `Base`. Every `Render` body is the same: `defaultRow(o,row)` → `if m.specs.isEmpty() { return }` → `m.specs.realize(...)` → `cols.hydrateRow(row)`. Example: `render/cm.go:34-45` and `render/generic.go:29-43`, repeated in about 30 files. `grep -c "specs.realize"` appears in 20+ files. Each file has a `var defaultXXHeader = model1.Header{...}` of `colNamespace, colName, …, colValid(wide), colAge(time)` (e.g. `cm.go:25`, `sa.go:17`, `rs.go:34`, `sts.go:17`, `dp.go:20`). About 33 files hand-roll `ID = client.FQN(ns,name)` plus `Fields{...}` plus `stashAge(...)`, and 30 call `runtime.DefaultUnstructuredConverter.FromUnstructured` into a typed struct. All of that could be a column-spec table.
2. **Two pod-status implementations.** `render/pod.go:465 (*Pod).Phase` and `render/pod.go:569 PodStatus` compute the same kubectl-style status (SchedulingGated, init containers, waiting/terminated reasons, `Signal:`/`ExitCode:`). One feeds the table and the other feeds `dao/pod.go:633` (sanitize). `initContainerStatus` (l.633) and `initContainerPhase` (l.519) are likewise duplicated.
3. **View-layer copy/paste.** There are 32 `NewBrowser(gvr)` constructors and 26 files use the extender chain. `logOptions(prev bool)` is re-implemented in 6 views (`container`, `dp`, `ds`, `job`, `pod`, `sts`) and `getInstance` in 4 (`view/sts.go:56-60`). `dao/*.GetInstance` exists 7 times with different return types (cronjob, dp, ds, job, pod, sts, svc). `dp.go` vs `sts.go` differ only by type names (diff after renaming is 111 lines of mostly noise). Many are about 70-line files such as `cm.go`, `sa.go`, `ds.go`, `job.go`, `rs.go`. They do the same thing: a key binding plus `showPods` via a selector.
4. **Registries by hand, in four places:** `model/registry.go` (GVR → DAO + renderer, about 39 entries), `dao/accessor.go` (about 22), `view/registrar.go` (about 40 viewers, split across `coreViewers`/`appsViewers`/`rbacViewers`/…), and `dao/registry.go` `loadK9s` (synthetic metas, about 90 lines). Adding one resource touches 3-4 files, and they can drift apart.
5. **Global mutable state:** `dao.MetaAccess` (`dao/registry.go:60`), `model.Registry`, `dao.RestMapping`, `dao/accessors`, `client.NoGVR` and interned GVRs, `vul.ImgScanner`, `view.customViewers`, `config.App*` path variables (about 12 package-level strings set by `InitLocs`), `data.JSONValidator`, `view.ExitStatus`, `client.Version`. The `Meta` reload is racy with views that read it.
6. **Forked UI stack.** `derailed/tview` and `derailed/tcell` are forks with a `go.mod` pin. UI code is tightly coupled to tview primitives (`tview.TextView`, `Table`, `Pages`). Layout and key handling live inside model-ish code (`ui.KeyActions` mixed with `dao`).
7. **Layering violations** (see §2): `dao → render`, `render → vul`, `config → view/cmd`, `model → view/cmd`. This is why `model/registry.go:15` has a `BOZO`. There are 16 `BOZO` comments in the non-test code (e.g. `dao/generic.go:40 "no auth check??"`, `watch/factory.go:345`).
8. **Giant switches and functions.** `view/command.go` `specialCmd` is a manual if/switch over `Is*Cmd()` methods. `ui/dialog/plugin_inputs.go` `ShowPluginInputs` is 150 lines. `ui/key.go` `initKeys` is 118 lines (a manual rune → `tcell.Key` table). `dao/pod.go` `tailLogs` is 117 lines, `view/pf_dialog.go` `ShowPortForwards` is 84 lines, `dao/registry.go` `loadK9s` is 89 lines of literals.
9. **Shelling out to `kubectl`** for edit, shell, attach, logs piping and the `dir` view (`view/exec.go:62,259`, `runK`/`runKu`, 10 call sites). That is a hard runtime dependency that is not mentioned in the packaging, and it prevents native, testable behaviour. Node shell also depends on a privileged pod plus kubectl.
10. **Dual data paths** (informer for typed kinds, raw REST Table for generic) with different semantics: the generic one re-lists each tick (no watch, `dao/table.go:List`) and decodes rows in a worker pool.
11. **Dead / duplicated code:** `model1/pool.go` is an unused copy of `internal/pool.go`. The README documents Popeye but there is no code. `ui/config.go:317 "!!BOZO!! Lame move out!"`. `PspGVR` for PodSecurityPolicy (removed in k8s 1.25) is still defined (`client/gvrs.go`).
12. **Four near-identical fsnotify watchers** in `ui/config.go` (lines 64, 110, 159, 192) for views, jumps, skin and plugins.
13. **Error handling by logging:** config load errors are joined and logged, so most failures degrade silently (README says "be sure to watch k9s logs").

---

## 7. Performance & concurrency model

- **Framework:** tview's single UI goroutine. All off-thread updates go through `QueueUpdateDraw` (49 call sites). About 54 `go` statements in non-test code. No work-stealing, just goroutine-per-feature with `context.Context` cancel.
- **Informers:** `watch.Factory` keeps a `DynamicSharedInformerFactory` per namespace (`ensureFactory`), 10 min resync (`defaultResync`), and gates creation with `CanForResource` (a `SelfSubjectAccessReview` per verb). Informers start lazily the first time a GVR is viewed. `Terminate()` closes `stopChan` and drops all factories, which is how context and namespace switching works (full teardown). `WaitForCacheSync` is polled at 500 ms.
- **Refresh loop:** `model.Table.updater` ticks every `refreshRate` (default 2 s, floor 2 s, first tick 300 ms) and re-lists and **re-renders every row**, then diffs against the previous snapshot (`RowEvents`/`Delta`). It is poll-over-cache, not event-driven. Overlapping ticks are dropped with an atomic CAS (`inUpdate`). Failures use `cenkalti/backoff` with a 2 min cap, then `fireTableLoadFailed`.
- **Metrics:** polled per tick, only when the view asks for them (`KeyWithMetrics`). `MetricsServer.FetchPodsMetricsMap(ctx, ns)` does a metrics-server list per refresh for pods and nodes. The pod rows merge it in (`PodWithMetrics`). There is no caching between ticks and no `--no-metrics` knob except `disablePodCounting`. Node `podCounts()` walks every pod in the informer cache on each node refresh (`dao/node.go:209`).
- **Cluster info header:** `App.clusterUpdater` every 15 s with exp back-off. It calls `BailOut(1)` (app shutdown) when it gives up.
- **Pulses:** `PulseHealth` every 10 s, one list per GVR; `Recorder` every 1 min.
- **Logs:** one goroutine per container stream (`tailLogs`), channel buffered `logBufferSize` (50), flush ticker 50 ms, bounded `LogItems` ring (`logger.buffer`, default 1000). Under high throughput lines are dropped when the channel is full, which is why that knob exists.
- **Worker pools:** `internal.WorkerPool` (size 10) to decode `Table` rows (`dao/table.go:109`) and tree hydration (`model/tree.go:296`).
- **Hot spots:**
  - Full re-render and sort of all rows every tick, which hurts above about 5-10k rows (large pod counts, all-namespaces).
  - `render/pod.go` converts `Unstructured` into a typed `v1.Pod` for every row on every tick.
  - Per-tick metrics REST calls.
  - Generic resources re-list from the API server every tick.
  - Namespace switch destroys all informers.
  - XRay rebuilds the whole tree and does a `Diff`.
  - Vulnerability scanning is CPU- and memory-heavy (embedded grype and syft pull in a huge dependency tree; `go.mod` has 418 lines of deps).

---

## 8. Testing

- 221 `_test.go` files, 591 `func Test…`, about 322 `t.Run` subtests, about 25k test LOC. 25 files are `_int_test.go`, which are "internal" white-box tests, not e2e.
- **Test files per package (non-test files in brackets):** render 43 [50], view 45 [73], config 28 [29], ui 23 [28], dao 19 [49], model 16 [23], xray 11 [12], model1 8 [11], client 6 [8], tchart 6 [5], port 5 [5], vul 3 [6], watch 2 [3], health 1 [2]. **No tests:** `perf`, `slogs`, and `cmd/` has only trivial ones.
- **Well covered:** renderers (golden-ish row assertions against `testdata/*.json`), config parsing and JSON-schema validation (`config/*_test.go`, `testdata/`), `view/cmd` interpreter, log options/items, xray trees, key/action tables, sorting and filtering.
- **Weak:** `dao` (the biggest and most logic-heavy package, 19/49 files), live-cluster behavior (no envtest/kind e2e at all), the port-forward and exec paths, `watch.Factory` concurrency, TUI interaction (there are no tcell simulation-screen flows beyond unit widgets), drain/rollback/scale/restart, and the plugin execution pipeline.
- Mocks are hand-written (`config/mock/test_helpers.go`, fake `Connection` in `client/helper_test.go`), with 10 `testdata/` dirs. CI is `test.yml` + `lint.yml` (golangci-lint) + stale bots. No fuzzing, no benchmarks, no snapshot tests of rendered screens.

---

## 9. Rewrite implications for k9rs (recommendations)

**Maps cleanly to Rust traits**
- `client.Connection` → a `Cluster` trait (or struct) over `kube-rs` `Client`, with `can_i()` (SSAR cache), `discovery`, `metrics`. Do not mirror the 25-method interface. Make a `Client` newtype plus injectable `trait Api` for tests.
- The capability interfaces (`Describer`, `Loggable`, `Scalable`, `Restartable`, `Nuker`, `NodeMaintainer`, `ContainsPodSpec`, `Valuer`, …) become small traits or, better, **enum-dispatched capabilities declared per kind**. The view asks `kind.supports(Action::Scale)`, not a type assertion.
- `GVR` → an interned `Gvk/Gvr` newtype (`Arc<str>` or `u32` id) so it can key maps.
- `model1.TableData`/`RowEvent`/`Delta` → plain structs with an `im`/diff-based update. This is the part to keep nearly as-is.
- Observable models + listeners → `tokio::sync::watch` or `mpsc` channels plus a single `AppState` reducer (Elm/`ratatui` style), instead of listener interfaces and mutexes.

**Make it data-driven rather than code**
- **One generic `Resource` pipeline**, using `kube::runtime::watcher/reflector` stores for all kinds (typed or `DynamicObject`). Columns come from a declarative `ColumnSpec` table (name, JSONPath/fn, wide, time, number, color rule) per GVK, embedded as TOML/YAML, with the *same* syntax users already have in `views.yaml`. This collapses the 40 render files, 4 registries and 40 view constructors into one registry plus about 1.5k LOC of column definitions. Only genuinely computed fields (pod status, ready counts, node roles, CPU/mem %) stay as small Rust functions referenced by name.
- Fall back to the apiserver's `as=Table` columns for CRDs and anything unknown, as k9s does, but drive it from the watch stream plus a periodic `Table` fetch only for printer-column kinds.
- **Actions as data:** a table of `{key, label, applies_to(kind|caps), dangerous, handler}`, merged with plugins and hotkeys, replacing the extender decorator chain (and the `bindKeysFn` mutations). Plugins and jumps are already declarative. Keep the YAML schemas (compat), add the same JSON-schema check, but make validation errors visible in the UI.
- Skins: keep the YAML schema (44 skins exist), parse to a `Theme` struct. Consider also supporting bat's `.tmTheme` or `syntect` for YAML and describe highlighting.
- Aliases and command parsing: build from a single `CommandGrammar` (nom or hand-rolled) with tests, with `:cmd [ns] [/re | -l sel | -f fuzzy | @ctx]`.

**Do differently**
- **Event-driven rendering** from watch events (incremental row upsert/delete) instead of re-listing and re-rendering every 2 s. Cap redraw rate. Sort and filter lazily. Virtualize the table so only visible rows are formatted. This is the largest performance win over k9s. Keep metrics on their own slower timer and cache the result.
- **Native everything:** do edit, exec, attach, and `cp` through kube-rs `AttachedProcess` or exec, with `$EDITOR` handled by the app (suspend the TUI, write a temp file, apply with server-side apply) and no `kubectl` binary needed. Keep external-command execution for plugins only. Port-forward via kube-rs `Portforwarder` (also websocket).
- **Single place for pod status** (and one status → color/health mapping that feeds table, pulses, sanitize and xray).
- **Fix the layering:** `core` (cluster, resources, specs) → `data` (stores, tables) → `app` (state, commands) → `ui` (ratatui). No back-edges. Prefer a cargo workspace such as `k9rs-core`, `-config`, `-ui`, `-bin`.
- Avoid global mutable registries: build a `Registry` at startup (including discovery and CRDs) and pass it via an `Arc`. Context switching constructs a new `ClusterSession` and drops the old one instead of a global reset.
- Concurrency: tokio tasks with `CancellationToken` per view, bounded channels, drop-oldest for logs with a visible "N dropped" indicator (k9s silently drops).
- Make errors first-class: a status bar and error pane in place of log-only diagnostics.

**What to drop or defer**
- Embedded grype/syft (huge, slow to build). Replace with a plugin or an optional `trivy`/`grype` subprocess integration, or `--features vuln`.
- `hey`-based benchmarks as a first-class built-in. Keep as a small `reqwest` or `oha` style feature later.
- `PodSecurityPolicy`, deprecated GVR handling beyond discovery, the `cow`, the Popeye docs, `perf`/`slogs`/`color`/`model1/pool` packages (the Rust ecosystem covers them with `tracing`, `owo-colors`, `tokio`).
- tview-specific constructs (the `Pages` stack, form dialogs). Rebuild with `ratatui` widgets and a modal stack.
- The `internal` vs `model1` naming split.

**Priority order for MVP:** (1) client + discovery + reflector store; (2) generic table pipeline with column specs and filters (regex, inverse, label, fuzzy); (3) pods/nodes/deploys with logs, describe, YAML, delete; (4) command mode, aliases, namespaces, contexts, read-only; (5) shell/port-forward/scale/restart/drain; (6) skins, hotkeys, plugins, custom views, jumps (config compat); (7) pulses, xray, helm, RBAC, references; (8) optional extras (vuln scan, benchmarks).
