# Keys and commands

Sources: the action table (`crates/k9rs-resources/src/actions.rs`), the key
table (`crates/k9rs/src/keys.rs`, `crates/k9rs-tui/src/keymap.rs`) and the view
key handlers. An action appears only on kinds that support it; the footer shows
what applies. `shift-x` means typing `X`. The keys below are the defaults: the
[preset](#presets) and [`keymap.yaml`](#remapping-keys-keymapyaml) move them,
and the footer and `?` show the keys in effect.

## Everywhere

| Key | Does |
|---|---|
| `:` | command prompt (`tab` completes, `up`/`down` history) |
| `/` | filter (tables), search (text views) |
| `esc` | clear the filter, else go back |
| `q` | go back; at the top view close the [pane or tab](#tabs-and-split-panes), else quit |
| `ctrl-c` | quit |
| `ctrl-p` | command palette (`ctrl-k` is taken by kill) |
| `?` | help; again closes it |
| `ctrl-a` | aliases; again closes them |
| `-` | the previous view; again comes back (k9s, like `cd -`) |
| `ctrl-e` / `ctrl-g` | hide or show the header / breadcrumbs |
| `[` / `]` | back / forward in the view history, per context (as k9s): tables, YAML, describe, logs, Helm pages, `:diff` and `:logs` |
| `alt-1` … `alt-9` | switch to a pinned context (`:pin`); remappable as `context.pinned_N` |

While another program has the terminal (a shell, an editor, a foreground plugin,
a credential prompt), `ctrl-c` is for that program and k9rs stays. A credential
plugin still running a second later is interrupted again, then killed.

## Tabs and split panes

Each tab, and each pane of a split tab, has its own views, breadcrumbs, history,
namespace and filter. Keys, the footer and commands act on the focused pane
(thick frame); a mouse click focuses the pane or tab it lands on. A tab holds up
to four panes, all side by side or all stacked (the last split decides). The tab
bar appears with the second tab; `ui.crumbsless` hides it like the breadcrumbs.

| Key | Command | Action | Id in `keymap.yaml` (`global`) |
|---|---|---|---|
| `alt-t` | `:tab [command]` | new tab with the current view, or with the command (`:tab pods kube-system`) | `tab.new` |
| `alt-w` | `:tabclose` | close the tab; closing the last one quits | `tab.close` |
| `}` / `{` | `:tabnext`, `:tabprev` | next / previous tab | `tab.next`, `tab.prev` |
| `f1` … `f9` | `:tab <n>` | go to tab n | `tab.go_1` … `tab.go_9` |
| `alt-v` | `:vsplit [command]` | split side by side | `pane.split_vertical` |
| `alt-h` | `:split [command]` | split one above the other | `pane.split_horizontal` |
| `alt-o` | `:focus` | focus the next pane | `pane.focus_next` |
| `alt-q` | `:close` | close the pane (and its tab, if it was the only one) | `pane.close` |

`q` at the bottom of a pane's views closes the pane (or tab) while there is more
than one, and otherwise quits; `:q` always quits. A `keymap.yaml` entry that
takes one of these keys for another action wins, with no need to unbind it
first. `f1`…`f9` do nothing until
there is a second tab, so hot keys and plugins may use them without
`override: true` (with the tab present, a plugin without it does not get the
key). On macOS the `alt` keys need the terminal to send Option as Meta.

A context switch (`:ctx`, `alt-1`…`alt-9`, `@context`) applies to the whole app,
as there is one cluster session: every tab and pane stays and shows the same kind
in the new context, in its namespace. With `k9rs.restore_tabs: true` the tabs of
each context are remembered in `state.yaml` (kind, namespace, filter and layout;
drill-downs and object views are not) and opened again, instead.

## Tables

| Key | Does |
|---|---|
| `up`/`k`, `down`/`j` | move |
| `g`/`home`, `G`/`end` | first, last row |
| `pageup`/`ctrl-b`, `pagedown`/`ctrl-f`, `ctrl-u` | page up, page down, half page up |
| `left`, `right` | scroll columns |
| `space`, `ctrl-space`, `ctrl-\` | mark, mark range, clear marks |
| `ctrl-w` | wide columns |
| `n` / `w` | copy the row's namespace / show the whole kind in that namespace (namespaced kinds, k9s) |
| `shift-n`, `shift-a`, `shift-s` | sort by name, age, status |
| `shift-o` | sort by the selected column (k9s); again flips the direction |
| `shift-c` | choose the columns: `space` shows or hides, `shift-j`/`shift-k` move, `r` goes back to the default, `enter` applies; remembered per kind |
| `shift-left`, `shift-right` | move the selected column, wrapping (k9s); wide columns only when shown |
| `enter`, double click | drill down (mouse: `ui.enableMouse`) |
| `ctrl-s` | save the table (the rows shown, all columns) as CSV to `<screen dump dir>/<cluster>/<context>/` (`screenDumpDir`, else `<state dir>/screen-dumps`) |
| `ctrl-z` | show only rows that are not healthy, and back |
| `0`, `1`–`9` | all namespaces, favourite namespaces (namespaced kinds) |
| `c` | copy the name (on nodes: cordon, unless read-only) |
| `shift-x` | xray the selected object |
| `r` (in `:ctx`) | rename the context ✎. This **writes your kubeconfig**: the dialog names the file, only the name (and `current-context`) changes, comments and layout stay, and the old file is kept as `<file>.bak`. Its k9rs settings and pin move with it. Refused when the file cannot be edited that safely |
| `ctrl-o` | explain: browse the schema of the table's kind ([below](#explain)) |
| `shift-e` | events of the selected object, live, newest first (`y`/`d` on a row show the event) |
| `shift-y` | why: why the selected object is not healthy ([below](#why-and-timeline)) |
| `shift-t` | timeline: the selected object's state changes this session ([below](#why-and-timeline)) |
| `shift-h` | hide or show completed pods (pod tables; remembered) |
| `shift-w` | add or remove the `EV` column (mixed-kind views too), which marks with `⚠` the objects with a `Warning` event in the last hour (on from the start with `ui.eventMarkers: true`; it costs an events watch per open table) |
| `ctrl-s` (in the filter prompt) | save the filter for this kind; `up`/`down` recalls it |

## Actions on the selected row

Actions marked ✎ change the cluster and are absent in read-only mode. Actions RBAC
refuses are greyed out at the end of the footer and marked `not allowed` in the
command palette.

| Key | Action | Kinds |
|---|---|---|
| `y` | YAML | any |
| `d` | describe | any |
| `x` | decode | secrets |
| `o` | show the node the pod runs on | pods |
| `u` | used by: the workloads (and pods no controller owns) that use it; `enter` goes to one | configmaps, secrets, serviceaccounts, persistentvolumeclaims, priorityclasses |
| `f` | show the port-forwards (`:pf`), when the object has one | pods, containers, services, deployments, statefulsets, daemonsets, replicasets |
| `shift-j` | jump to the owner: the controlling one, else a picker when there are several | any object with `ownerReferences` |
| `z` | replica sets of the deployment | deployments |
| `l` / `p` | logs / previous logs | pods, containers, workloads |
| `e` | edit ✎ (text that does not reach the cluster is kept in `<state dir>/drafts` and offered at the next `e`) | editable kinds |
| `ctrl-d` | delete ✎ (type the name, or `delete N` for several: namespaces, nodes, CRDs, persistent volumes, cluster roles and bindings, and any multi-row delete) | deletable kinds |
| `ctrl-k` | kill ✎ | pods |
| `z` | sanitize ✎: delete every pod of the view whose status is `Completed`, `Pending`, `CrashLoopBackOff`, `Error`, `ImagePullBackOff`, `ContainerStatusUnknown`, `Evicted` or `OOMKilled` (k9s' list). The dialog names them and takes `delete N` (the name for one) | pods |
| `s` | shell ✎ | pods, containers |
| `s` | node shell ✎ (needs the `nodeShell` feature gate; type the node name) | nodes |
| `shift-d` | node debug ✎: a pod of the debug image on the node with its namespaces and `/host`, deleted afterwards (same gate and confirmation) | nodes |
| `s` | scale ✎ | deployments, statefulsets, replicasets |
| `s` | suspend or resume ✎ | cronjobs, [Flux kinds](#flux-cd-and-argo-cd) |
| `a` | attach ✎ | pods, containers |
| `shift-d` | add an ephemeral debug container and attach ✎ | pods, containers |
| `t` | copy files to or from the container ✎ (`esc` cancels a running copy) | pods, containers |
| `ctrl-n` | create an object of this kind from a template in `$EDITOR` ✎ | resource tables |
| `shift-f` | port-forward (see [Port-forwards](#port-forwards)) | pods, containers, services, deployments, statefulsets, daemonsets, replicasets |
| `r` | restart ✎ | deployments, statefulsets, daemonsets |
| `r` | drain ✎ (type the name to confirm; `esc` in the progress dialog cancels and reports what was evicted) | nodes |
| `ctrl-l` | rollback ✎ | deployments, replicasets |
| `i` | set image ✎ | pods, deployments, statefulsets, daemonsets, replicasets, jobs, cronjobs |
| `t` | trigger ✎ | cronjobs |
| `c` / `u` | cordon / uncordon ✎ | nodes |
| `r` | reconcile ✎ (every marked row) | [Flux kinds](#flux-cd-and-argo-cd) |
| `shift-r` | force reconcile ✎ (every marked row) | helmreleases, resourcesetinputproviders, fluxinstances |
| `r` / `shift-r` | refresh / hard refresh ✎ (every marked row) | applications (Argo CD) |
| `shift-z` | sync ✎ (prune is off; on, type the name) | applications (Argo CD) |
| `s` | auto-sync off / on ✎ | applications, applicationsets (Argo CD) |

Tables of kinds without a built-in descriptor (custom resources) have `e`, `ctrl-d`, `ctrl-n`, `shift-j` and plugins.
A draft of `:create` / `ctrl-n` is kept and offered again in the same way.

### Flux CD and Argo CD

Each of these actions is one patch of the object, as the controllers expect it
([ADR-0012](adr/0012-gitops-actions.md)): no `flux` or `argocd` CLI and no Argo
CD login is needed, only RBAC `patch` on the kind. The idea comes from
[sofka](https://github.com/nklmilojevic/sofka).

- **Flux kinds:** kustomizations, helmreleases, gitrepositories,
  ocirepositories, helmrepositories, helmcharts, buckets, imagerepositories,
  imageupdateautomations, alerts, receivers, terraforms, resourcesets,
  resourcesetinputproviders and fluxinstances. `r` sets
  `reconcile.fluxcd.io/requestedAt`; `shift-r` also sets
  `reconcile.fluxcd.io/forceAt` (HelmRelease, ResourceSetInputProvider and
  FluxInstance). `s` flips `spec.suspend`, or for the Flux Operator's kinds the
  `fluxcd.controlplane.io/reconcile` annotation; resuming also asks for a
  reconcile.
- **Argo CD Applications:** `r` / `shift-r` set
  `argocd.argoproj.io/refresh` to `normal` / `hard`. `shift-z` starts a sync as
  the Argo CD API server does, with the sync options and retry of the
  Application's sync policy; it is refused while an operation is running, and
  retried once if the Application changed while the dialog was open. `s` turns
  automated sync off and keeps the policy in the annotation
  `k9rs.dev/argocd-automated`; `s` again puts it back (or `automated: {}` when
  there is none).
- **Argo CD ApplicationSets:** `s` sets `applicationsSync: create-only` and back
  (kept in `k9rs.dev/argocd-applications-sync`).

`shift-r` and `shift-z` are built in on these kinds only. A plugin on them (the
k9s Flux, Argo CD, cert-manager or external-secrets plugins) keeps its key on
every other kind; on these kinds the built-in action wins unless the plugin has
`override: true`, and `:warnings` names the plugin (not when its scope is a
short name). A hot key on `shift-r` or `shift-z` needs `override: true`, as hot
keys work in every view.

## YAML and describe views

| Key | Does |
|---|---|
| `n` / `N` | next / previous match |
| `w` / `ctrl-w` | wrap |
| `up`/`k`, `down`/`j`, `left`/`h`, `right`/`l` | scroll |
| `g`, `G`, `pageup`, `pagedown`, `ctrl-u`, `ctrl-d` | jump, page, half page |
| `c` | copy the view |
| `x` | decode or encode a secret (YAML). Until then the `last-applied-configuration` annotation, which repeats the values, is left out of the view, the copy and the diff (the buffer of `e` leaves it out as well, says so in a comment, and saving leaves it on the Secret unchanged; values are the base64 the object holds) |
| `ctrl-o` | explain: browse the schema of the object's kind |
| `shift-d` | diff against last-applied, and back; the diff follows changes to the object and names the field manager of each line. A Secret's values are redacted unless the view was decoded |
| `m` | show managed fields (YAML); in the diff: hide or show the field managers |
| `a` | all values (Helm values) |

## Port-forwards

The `PF` column shows `Ⓕ` on pods, services and containers with an active
forward. A deployment, statefulset, daemonset or replicaset forwards to one of
its ready pods and moves to another when that pod goes away. With
`k9rs.restore_port_forwards: true`, saved forwards start again on connect.

The dialog's `Also forward` field takes more ports, comma-separated, to start
several forwards at once.

`shift-f` reads two k9s annotations from a pod or a workload's pod template;
on a service it reads those of the ready pod behind it, as k9s does (ports the
service does not serve are forwarded on that pod). Their value is a
comma-separated list of `[container::][local:]port`, where `port` is a number
or a port name.

| Annotation | On `shift-f` |
|---|---|
| `k9scli.io/auto-port-forwards` | starts the listed forwards without a dialog |
| `k9scli.io/port-forwards` | preselects the listed ports in the dialog |

## Logs

| Key | Does |
|---|---|
| `f` | follow on/off |
| `0`–`6` | tail, head, last 1m, 5m, 15m, 30m, 1h |
| `t` / `shift-t` | timestamps / UTC or local |
| `w` | wrap |
| `p` / `shift-p` | source prefix / source list (mute) |
| `shift-j` / `shift-l` | JSON pretty form / level filter |
| `E` (or `:jaq`) | run a `jaq` (jq) expression on JSON lines; an empty one switches it off |
| `/`, `n`, `N` | search |
| `c` / `s`, `ctrl-s` | clear / save (to a new file readable by you only; marks are saved as a line of dashes). With `--keymap emacs`, `ctrl-s` searches |
| `m` | mark: a line across the view after what is there, and follow |
| `a` | every container of the pod, and back (also `:all-containers`); not for workloads, which already read all |
| `shift-k` | column lock: keep the horizontal scroll while new lines arrive (`logger.columnLock` sets the start) |
| `\|` | pipe the visible text to a command (no shell unless "sh -c" is ticked; also `:pipe`). `up` recalls earlier commands, which are kept in `state.yaml` (so do not type secrets into them) |

The `jaq` expression replaces each JSON line with what it yields (strings as
they are, other values as compact JSON); a line it yields nothing for is hidden,
and so are lines that are not JSON. `s` still saves the raw lines; `|` pipes what
is shown. To keep the view responsive, `def`, `range`, `repeat`, `while`,
`until`, `recurse`, `combinations`, `input`, `env`, `halt`, `debug` and `stderr`
are refused, lines over 32 KiB are not evaluated and at most 16 outputs are taken
per line. The expression runs on its own thread (the status line shows `…` while
lines are waiting) and is switched off when it finishes no line for 2 s.

Bytes that are not UTF-8 show as `�`. A line longer than
`k9rs.logs.max_line_bytes` (65536) is cut there and ends in
`…[N bytes truncated]`; the rest is not kept, so `s` saves the cut line.

## Other views

| View | Keys |
|---|---|
| `:helm` | `enter` history, `v` values, `m` or `y` manifest, `n` or `d` notes, `shift-d` diff, `ctrl-d` uninstall ✎ (releases), `r` rollback ✎ (history) |
| `:xray` | `j`/`k` move, `space` mark, `ctrl-space` mark range, `ctrl-\` clear marks, `-` collapse, `left`/`right` fold, `g`/`G` ends, `enter` or double click open YAML; the [table keys](#tables) act on the node's object (`d`, `y`, `l`, `p`, `x`, `E`, `e`, `ctrl-d`, `s`, `a`, …), remapped under `table:`; with nodes marked, delete, kill, restart and the other multi-row actions apply to all of them; the footer greys what RBAC or read-only mode refuses on the node |
| `:pf` | `ctrl-d` stop the selected or marked forwards |
| `:pulses` | `left`/`right`, `up`/`down`, `h`/`l`, `j`/`k`, `tab` choose a tile (on the pods tile: its running, pending or failed row), `enter` opens its list (those pods) |
| `:capacity` | `tab` nodes or namespaces, `j`/`k` and `pageup`/`pagedown` move, `g`/`G` ends, `h`/`l` scroll columns, `shift-n`, `shift-c`, `shift-m`, `shift-p` sort by name, CPU requests, memory requests, pods, `<`/`>` sort by the previous or next column, `shift-i` reverse, `enter` open |
| log source list (`shift-p` in logs) | `j`/`k` or `up`/`down` move, `space`/`enter` mute or unmute, `esc` or `shift-p` close |

## Explain

`:explain [<kind>[.field.path]]` or `ctrl-o` in a table or YAML view shows a
kind's fields from the server's OpenAPI v3 schema, CRDs included: name, type,
`-required-`, and below the list the description, enum values and default of
the field under the cursor. Without an argument `:explain` takes the kind of
the view. Documents are cached next to the discovery cache.

| Key | Action | Id (`panels`) |
|---|---|---|
| `enter`, `l`, right | into the field | `table.enter`, `nav.right` |
| `backspace`, `h`, left, `esc` | up (`esc` closes at the top) | `panel.back`, `nav.left` |
| `j`/`k`, `g`/`G`, `pageup`/`pagedown` | move | `nav.*` |
| `/` | search field names below the current one; `enter` goes there | `prompt.filter` |

The keys that open it are `table.explain` and `detail.explain`.

## Why and timeline

`shift-y` on any table row (or an xray node), or `:why`, explains why that
object is not healthy, from the object, the objects around it and its recent
`Warning` events; no AI, and nothing is asked of anything but the API server.
Each line has a level in the skin's colours with a mark that reads without
colour: `✗` broken, `!` worth a look, `✓` healthy, `·` a fact, `»` what the
cluster said. A healthy object gets one `✓` line.

What it looks at: pods (phase, conditions, each container's waiting or
terminated reason, `CrashLoopBackOff`, image pulls, `OOMKilled` with the
memory limit, probes, the scheduler's event when unschedulable, the last
termination); deployments, stateful sets, daemon sets and replica sets
(rollout, ready against desired, the first 10 pods holding it up with their
problems); jobs (failed or complete, `backoffLimit`, failed pods); cron jobs
(suspended, last schedule and success, the newest jobs); claims (unbound,
resize pending, the pods that mount it); nodes (`Ready`, pressure, cordon,
taints); services (selector against pods and ready endpoints, `targetPort`s no
pod declares); any other kind by its conditions. What RBAC does not let it read
says `unknown (forbidden)`, never "none".

`shift-t`, or `:timeline`, lists the state changes of the selected object
that the open views' watches saw during this session, newest first: created
and deleted, spec changes (generation), pod phase, container restarts (init
and sidecar containers too) and waiting reasons, `Ready` flips, a workload's
ready replicas, `Available` and `Progressing`. It is kept in memory only, at
most 50 entries per object and 2000 objects (the least recently changed go
first), covers only kinds a view was watching, and a context switch clears it.

| Key | Action | Id (`panels`) |
|---|---|---|
| `j`/`k`, `g`/`G`, `pageup`/`pagedown` | move | `nav.*` |
| `enter` | on a line ending in `→`: open that object in its table | `table.enter` |
| `r` | why: gather the evidence again | `why.refresh` |
| `esc` | close | `view.back` |

The keys that open them are `table.why` and `table.timeline`. Both views only
read, so read-only mode has them too.

The idea of both views comes from [sofka](https://github.com/nklmilojevic/sofka)
(its *Explain* and *Timeline*).

## Hot keys and jumps

`hotkeys.yaml` (k9s format) binds a key to a `:command`:

```yaml
hotKeys:
  deployments:
    shortCut: Shift-1
    description: Deployments
    command: ':deploy'
    keepHistory: true   # false (default): the view replaces the ones below
    override: false     # true: take a key that is already in use
```

A key that is built in or a plugin's is not bound without `override: true`;
this is reported at start. `ctrl-c` cannot be taken. The footer lists the hot
keys. `$NAME`, `$NAMESPACE`,
`$CONTEXT` and `$CLUSTER` in the command stand for the selected row and the
connection. Bound hot keys are listed in `:help`.

### Plugins that run shell scripts

`$NAME`, `$COL-…`, `$FILTER` and the other variables are pasted into plugin
arguments as they are, as in k9s; k9rs does not quote them, because a quoted
value would break the scripts that already quote the reference. Without a shell
that is harmless. A plugin runs a script when its command or any argument is:

- `sh`, `bash`, `zsh`, `dash`, `ash`, `ksh`, `mksh`, `yash`, `fish`, `csh` or
  `tcsh`, followed by `-c` (also combined, as in `-ec`) or `--command`;
  `fish` also followed by `-C` or `--init-command`;
- `pwsh` or `powershell`, with any flags or none;
- `cmd`, followed by `/c` or `/k`, alone or joined to the script (`/cecho …`).

Directories, letter case and `.exe` do not matter in these names, and wrappers
count (`env bash -c`, `kubectl exec … -- pwsh -c`). In such a script a value from
the cluster or the filter that holds anything but letters, digits and
`._-:/@=+,%` could run as code (`%` too, for PowerShell and `cmd`), so k9rs
shows the command and the value and asks first. It does not check `$INPUT_…`
(you typed it; a warning says it is pasted unquoted), the context, cluster and
user names of your kubeconfig, or scripts run by `ssh`, `watch` or another
program.

### When a plugin or hot key wants a built-in key

k9rs has more built-in actions than k9s, so a k9s plugin can ask for a key
that k9rs already uses (for example `shift-d`, which adds a debug container on
pods, or `shift-y` and `shift-t`, which the community `argocd`, `flux` and
`carvel` plugins use). The built-in action wins by default: the plugin is skipped, a message
names it at start, and `:warnings` says how to fix it. Either

- add `override: true` to the plugin (or hot key) to take the key in the
  views it applies to; the built-in action is then not on that key there, or
- give the plugin another `shortCut`.

The Flux CD and Argo CD keys `shift-r` and `shift-z` are built in on their
kinds only: see [Flux CD and Argo CD](#flux-cd-and-argo-cd).

Two plugins on the same key in overlapping views: the one with
`override: true` keeps it, else the one whose name sorts first; `:warnings`
names the hidden one.

`jumps.yaml` changes what `enter` does on a kind:

```yaml
jumps:
  apps/v1/deployments:
    targetGVR: v1/pods
    labelSelector: 'app={{ .metadata.name }}'
    fieldSelector: 'status.phase=Running'
    targetNamespace: ''   # '' = the object's, 'all', a name or a template
```

Templates are Go templates, as in k9s, limited to:

* values `.`, `.a.b`, `$`, `$.a.b`, strings, numbers, `true`, `false`, `nil`,
  `( … )` and `|` pipelines;
* the functions `index`, `len`, `slice`, `print`, `println`, `printf` (verbs
  `%s %v %d %q %%`), `urlquery`, `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `and`,
  `or`, `not`;
* `if` / `else if` / `else`, `with`, `range`, `end`, comments and `{{-` `-}}`.

A rule with any other function, a variable or `define`/`template` is listed by
`:warnings` at start and fails when used. A value the object does not have is
an error (Go would write `<no value>`). For kinds without a built-in view the
selectors see object metadata only.

## Differences from k9s

The keys follow k9s where k9rs has the feature. These differ.

| Where | k9s | k9rs |
|---|---|---|
| `:xray` | `enter` goes to the resource; no marks, no collapse key | `enter` opens its YAML; `space` marks (as in tables), `-` collapses, and the table's action keys work on the node |
| Port-forward dialog | container port, local port, address; comma-separated ports in the port field | the port is picked from a list, and more ports go in `Also forward` |
| Tabs and split panes | none | `{` / `}`, `f1`…`f9` and the `alt` keys ([above](#tabs-and-split-panes)) |
| `alt` keys on macOS | | the terminal must send Option as Meta (`alt-t`, `alt-v`, `alt-1`, …) |
| `ctrl-o`, `shift-c`, `shift-e`, `shift-w`, `ctrl-p` | not bound | explain, column chooser, events, warning marks, command palette |
| `shift-y`, `shift-t` | not bound (plugins of the k9s community collection use them: `argocd` on `Shift-Y`, `flux` and `carvel` on `Shift-T`) | [why and timeline](#why-and-timeline); such a plugin is skipped and named by `:warnings` unless it has `override: true` (see [above](#when-a-plugin-or-hot-key-wants-a-built-in-key)) |
| `shift-j` with several owners, one the controller | asks which | goes to the controller |
| `z` on pods (sanitize) | asks for a fixed phrase, deletes with grace period 0, the whole namespace | names the pods and takes `delete N`; each pod keeps its grace period; in a drilled-down view only its pods |
| Log views | `s` autoscroll, `f` full screen, `shift-c` clear, `shift-l` column lock, `c` copy | `f` follow, `c` clear, `s` also saves, `shift-l` level filter and `shift-k` column lock; there is no copy key |
| YAML and describe | `f` full screen, `r` auto-refresh | the settings `ui.defaultsToFullScreen` and `liveViewAutoRefresh` instead |

Not in k9rs:

| k9s key | Does in k9s | Instead |
|---|---|---|
| `u` on namespaces | use the namespace | `enter` |
| `b` on services | benchmark | |
| `ctrl-r` | refresh | tables are watched |

## Presets

`--keymap k9s|vim|emacs` (or `k9rs.keymap` in `config.yaml`, or `K9RS_KEYMAP`).

| Preset | Differs from the tables above |
|---|---|
| `k9s` (default) | |
| `vim` | the top of a list is `g g` |
| `emacs` | `ctrl-n`/`ctrl-p` also move; `ctrl-s` also searches; the palette is `alt-x`, create is `alt-n`, save table is `alt-s` (`ctrl-f`/`ctrl-b` page, as everywhere) |

## Remapping keys (`keymap.yaml`)

`keymap.yaml` in the k9rs config directory moves any built-in action. Its schema
is [`schema/k9rs-keymap.schema.json`](../schema/k9rs-keymap.schema.json).

```yaml
global:                       # everywhere
  prompt.command: ';'
table:                        # resource tables
  delete: ctrl-x
  logs: [shift-z, l]
  nav.top: g g                # sequences: movement, mark and sort actions only
logs:
  logs.follow: shift-f
unbind: [kill]                # off every key; `kill: []` does it in one section
```

The new keys replace the old ones, which become free for plugins and hot keys.
Sections are `global`, `table`, `detail`, `logs`, `xray` and `panels`
(`:pulses`, `:capacity`, `:explain`, why and timeline); an action listed under `global` that belongs to
narrower sections is moved in all of them. Keys are written `x`, `shift-x`,
`ctrl-o`, `alt-x`, `f5`, `space`, `enter`, `esc`, `tab`, `up`, `pageup`, ….

An entry with an unknown action, a key that cannot be read or a key another
action has on the same view is left at its default, and `:warnings` says how to
fix it. To swap two keys, move both. `ctrl-c` always quits. Keys typed into
prompts and dialogs are not remappable.

| Section | Action ids |
|---|---|
| `global` | `prompt.command`, `prompt.filter`, `view.back`, `view.quit`, `palette`, `history.back`, `history.forward`, `history.last`, `help`, `aliases`, `header.toggle`, `crumbs.toggle`, `context.pinned_1` … `context.pinned_9`, `tab.new`, `tab.close`, `tab.next`, `tab.prev`, `tab.go_1` … `tab.go_9`, `pane.split_vertical`, `pane.split_horizontal`, `pane.focus_next`, `pane.close` |
| `table` | row actions: `yaml`, `describe`, `decode`, `logs`, `logs_previous`, `edit`, `delete`, `kill`, `shell`, `attach`, `port_forward`, `debug`, `transfer`, `create`, `scale`, `restart`, `rollback`, `sanitize`, `set_image`, `trigger`, `suspend`, `reconcile`, `force_reconcile`, `refresh`, `hard_refresh`, `sync`, `autosync`, `cordon`, `uncordon`, `drain`, `show_node`, `show_forwards`, `jump_owner`, `replicasets`, `used_by` |
| `table` | `nav.up`, `nav.down`, `nav.top`, `nav.bottom`, `nav.page_up`, `nav.page_down`, `nav.half_up`, `nav.left`, `nav.right`, `table.mark`, `table.mark_range`, `table.mark_clear`, `view.toggle_wide`, `table.sort_name`, `table.sort_age`, `table.sort_status`, `table.sort_selected`, `table.column_prev`, `table.column_next`, `table.hide_completed`, `table.faults`, `table.columns`, `table.warnings`, `table.enter` |
| `table` | `table.events`, `table.why`, `table.timeline`, `node.debug`, `table.copy`, `table.copy_namespace`, `table.warp`, `context.rename`, `table.xray`, `table.explain`, `table.save`, `namespace.all`, `namespace.favorite_1` … `namespace.favorite_9`, `helm.values`, `helm.manifest`, `helm.notes`, `helm.diff`, `helm.rollback` |
| `detail` | `nav.*` (also `nav.half_down`), `view.toggle_wide`, `search.next`, `search.prev`, `detail.diff`, `detail.values`, `detail.managed`, `detail.decode`, `detail.copy`, `detail.explain` |
| `logs` | `nav.*`, `view.toggle_wide`, `search.next`, `search.prev`, `logs.follow`, `logs.timestamps`, `logs.utc`, `logs.source`, `logs.sources`, `logs.json`, `logs.level`, `logs.pipe`, `logs.jaq`, `logs.clear`, `logs.save`, `logs.mark`, `logs.all_containers`, `logs.column_lock`, `logs.tail`, `logs.head`, `logs.since_1m`, `logs.since_5m`, `logs.since_15m`, `logs.since_30m`, `logs.since_1h` |
| `xray` | `nav.up`, `nav.down`, `nav.top`, `nav.bottom`, `nav.left`, `nav.right`, `xray.mark`, `xray.mark_range`, `xray.mark_clear`, `xray.collapse`, `table.enter` |
| `panels` | `nav.*`, `table.enter`, `panel.back`, `panel.next_tab`, `why.refresh`, `capacity.sort_name`, `capacity.sort_cpu`, `capacity.sort_mem`, `capacity.sort_pods`, `capacity.sort_next`, `capacity.sort_prev`, `capacity.reverse` |

## Settings and flags that change behaviour

| Setting | Does |
|---|---|
| per-context `readOnly` (`clusters/<cluster>/<context>/config.yaml`) | overrides the global `readOnly`; `--readonly` wins over both. An unreadable file means read-only |
| `k9rs.fps`, `--fps` | caps redraws per second (1 to 120, default 60) |
| `k9rs.metrics_interval_secs`, `--refresh` | seconds between metrics-server polls (default 10) |
| `k9rs.logs.json_pretty: true` | log views start with JSON lines pretty-printed (`shift-j` toggles) |
| `ui.skin`, `--skin` | the skin; `--skin` also beats per-context skins. `system` is built in and uses only the terminal's own colours |
| `k9rs.skins: [{match: <regex>, skin: <name>}]` | a skin by context or cluster name, the first match; a context's own `skin` comes before it, `ui.skin` after |
| `k9rs.node_shell.deadline_secs` | how long a node shell or node debug pod may live (default 14400, four hours) |
| `k9rs.sparklines: true` | pod tables get a `CPU-TREND` column: a sparkline of the last 8 metrics polls, each pod on its own scale |
| `--headless`, `--logoless`, `--crumbsless`, `ui.crumbsless` | hide the header, logo, breadcrumbs (`ctrl-e`, `ctrl-g` toggle header and breadcrumbs) |
| `--keymap k9s\|vim\|emacs` | overrides `k9rs.keymap` |
| `noExitOnCtrlC` | `Ctrl-C` does nothing; `:q` quits |
| `ui.defaultsToFullScreen` | YAML, describe and log views hide the header, crumbs and footer |
| `screenDumpDir` | where `s` in a log view and `ctrl-s` on a table save (`<dir>/<cluster>/<context>/`) |
| `k9rs.sync_kubectl_context` | **modifies your kubeconfig**: switching context in k9rs sets `current-context` in the file that defines the context |
| `--refresh <seconds>` | the metrics-server poll interval (at least 1 s). Everything else is watched, so there is nothing to refresh |
| `config import --update` | lists what changed since the last import and what would be written (only new or changed k9s sources; replaced files are kept as `.bak`), then asks; `--yes` skips the question |

With `sync_kubectl_context`, only the `current-context` line is rewritten
(comments and formatting are kept), atomically and under `<file>.lock`. A file
that cannot be edited that way is left alone and reported. When a file earlier
in `KUBECONFIG` sets its own `current-context`, `kubectl` keeps using that one
and k9rs says so.

## Commands

| Command | Does |
|---|---|
| `:<kind> [ns] [-n ns\|-A] [-l selector] [--fields sel] [@context] [/filter]` | list a kind (alias, plural, kind or GVR); arguments come in [any order](#command-arguments) |
| `:ns [name[,name…]]`, `:ctx [name]` | namespaces, contexts (mark namespaces with `space`, then `enter`) |
| `:tab [command\|n]`, `:tabclose`, `:tabnext`, `:tabprev` | [tabs](#tabs-and-split-panes) |
| `:split [command]`, `:vsplit [command]`, `:focus`, `:close` | [split panes](#tabs-and-split-panes) |
| `:pin [context]`, `:unpin [context]` | pin a context (the current one by default) to the next free `alt-1`…`alt-9`; `:ctx` then shows a `PIN` column |
| `:pods ns1,ns2`, `-n ns1,ns2` | several namespaces in one table |
| `:pods,svc,deploy [ns]`, `:workloads` | several kinds in one table; named groups are `k9rs.views` in `config.yaml`. Each row takes the keys and plugins of its own kind; `ctrl-d`, `r`, `ctrl-k`, `c`/`u` apply to marked rows of several kinds with one confirmation |
| `:history` | visited views (`enter` jumps) |
| `:aliases`, `:crd`, `:help` | aliases, custom resource definitions, help |
| `:xray <kind> [ns]` | owner tree |
| `:pulses [ns]`, `:pu` | live cluster health tiles |
| `:diff <kind>/<name> <ns\|@ctx> [<ns\|@ctx>] [-n ns]` | diff two objects, read in the background (`esc` cancels while another context connects); the diff follows changes to both; in an all- or multi-namespace table the selected row's namespace is "here" |
| `:helm`, `:pf` | Helm releases, port-forwards |
| `:explain [<kind>[.field.path]]` | browse the schema of a kind (see [Explain](#explain)) |
| `:why`, `:timeline` | why the selected row's object is not healthy, its state changes this session (see [Why and timeline](#why-and-timeline)) |
| `:capacity [ns\|all]`, `:cap` | requests, limits and usage per node and namespace, for the pods of the current namespaces; `0` in the view shows all, `tab` switches tables |
| `:logs -l <selector> \| /<regex> [ns\|-A]` | follow the logs of every matching pod, including new ones; `-l` and `/regex` (on the pod name, no spaces) can be combined. With `-p` (`--previous`), as `kubectl logs -p`: the previous instance of every restarted container of the matching pods, once |
| `:jaq` | filter JSON log lines with a `jaq` expression (in a log view, as `E`) |
| `:readonly [on\|off]`, `:ro` | switch read-only mode (turning it off asks first) |
| `:warnings` | problems in the configuration files, with line and column; `Enter` shows the line |
| `:create [kind]` | template in `$EDITOR`, then server-side apply ✎ (quit unchanged to cancel) |
| `:apply <file>` | server-side apply a (multi-document) manifest ✎ |
| `:cp [ns/]pod[:container]:/path <local>`, or reversed | copy files; symlinks stay symlinks (a downloaded one that would lead out of the copy is skipped); needs `tar` in the container ✎ |
| `:q` | quit |

`tab` completes and the palette (`ctrl-p`) offers every command; one that needs
arguments is typed into the prompt for you.

### Command arguments

`:pod kube-system /re -l app=x @ctx` works in any order. A `/filter` may
contain spaces: it ends at the next `-l`, `--fields`, `-n`, `-A`, `@context` or `/`, so put
a namespace before it or use `-n`. `-f` does not end it (it is fuzzy filter
syntax), and quotes keep anything (`/'a @b'`). As in k9s, a bare `app=x` or
`env!=dev` is a label selector; quote a selector with spaces
(`-l 'env in (a, b)'`).
`--fields status.phase=Failed` keeps the objects whose fields match (checked by
k9rs on what it watches, comma-separated, `=` or `!=`).

### Aliases

`aliases.yaml` names a kind or a whole command line, as in k9s:

```yaml
aliases:
  dp: apps/v1/deployments
  pp: pods -l app=x
  ppp: pp kube-system     # an alias of an alias
```

What you type after an alias (`:pp default /web`) overrides its arguments.
Aliases that name each other in a circle are reported when used.

Read-only mode starts on with `--readonly`, else as the context's `readOnly`
says, else as the global `readOnly`. `:readonly` changes it until the next
context switch. `--readonly` can never be switched off. A configured
`readOnly: true` (context or global) cannot be switched off from the UI unless
`k9rs.allowReadOnlyOverride: true` is in `config.yaml` or
`K9RS_ALLOW_READONLY_OVERRIDE=1` is set.

Filters: `text` is a regex with smart case, `!text` inverts, `-l k=v` selects
labels, `-f text` (or `~text`) is fuzzy. `k9rs.default_filters` in
`config.yaml` (for example `{pods: "!Completed"}`) filters a kind when it opens.
