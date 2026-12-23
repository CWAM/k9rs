# Keys and commands

Sources: the action table (`crates/k9rs-resources/src/actions.rs`), the keymap
(`crates/k9rs-tui/src/keymap.rs`) and the view key handlers. An action appears
only on kinds that support it; the footer shows what applies. `shift-x` means
typing `X`. Built-in keys cannot be moved, except that `k9rs.keymap: vim` in `config.yaml`
makes the top of a list `g g`, and plugins and hot keys with `override: true`
may take a built-in key.

## Everywhere

| Key | Does |
|---|---|
| `:` | command prompt (`tab` completes, `up`/`down` history) |
| `/` | filter (tables), search (text views) |
| `esc` | clear the filter, else go back |
| `q` | go back; quit at the top view |
| `ctrl-c` | quit |
| `ctrl-p` | command palette (`ctrl-k` is taken by kill) |
| `[` / `]` | back / forward in the view history, per context (as k9s) |

## Tables

| Key | Does |
|---|---|
| `up`/`k`, `down`/`j` | move |
| `g`/`home`, `G`/`end` | first, last row |
| `pageup`/`ctrl-b`, `pagedown`/`ctrl-f`, `ctrl-u` | page up, page down, half page up |
| `left`, `right` | scroll columns |
| `space`, `ctrl-space`, `ctrl-\` | mark, mark range, clear marks |
| `w` / `ctrl-w` | wide columns |
| `shift-n`, `shift-a`, `shift-s` | sort by name, age, status |
| `shift-o` | sort by the selected column (k9s); again flips the direction |
| `shift-left`, `shift-right` | move the selected column, wrapping (k9s); wide columns only when shown |
| `enter` | drill down |
| `0`, `1`–`9` | all namespaces, favourite namespaces (namespaced kinds) |
| `c` | copy the name (on nodes: cordon, unless read-only) |
| `shift-x` | xray the selected object |
| `shift-e` | events of the selected object, live, newest first (`y`/`d` on a row show the event) |
| `shift-h` | hide or show completed pods (pod tables) |
| `ctrl-s` (in the filter prompt) | save the filter for this kind; `up`/`down` recalls it |

## Actions on the selected row

Actions marked ✎ change the cluster and are absent in read-only mode.

| Key | Action | Kinds |
|---|---|---|
| `y` | YAML | any |
| `d` | describe | any |
| `x` | decode | secrets |
| `l` / `p` | logs / previous logs | pods, containers, workloads |
| `e` | edit ✎ | editable kinds |
| `ctrl-d` | delete ✎ | deletable kinds |
| `ctrl-k` | kill ✎ | pods |
| `s` | shell ✎ | pods, containers |
| `s` | node shell ✎ (needs the `nodeShell` feature gate) | nodes |
| `s` | scale ✎ | deployments, statefulsets, replicasets |
| `s` | suspend or resume ✎ | cronjobs |
| `a` | attach ✎ | pods, containers |
| `shift-d` | add an ephemeral debug container and attach ✎ | pods, containers |
| `t` | copy files to or from the container ✎ (`esc` cancels a running copy) | pods, containers |
| `ctrl-n` | create an object of this kind from a template in `$EDITOR` ✎ | resource tables |
| `shift-f` | port-forward (see [Port-forwards](#port-forwards)) | pods, containers, services, deployments, statefulsets, daemonsets, replicasets |
| `r` | restart ✎ | deployments, statefulsets, daemonsets |
| `r` | drain ✎ (type the name to confirm) | nodes |
| `ctrl-l` | rollback ✎ | deployments, replicasets |
| `i` | set image ✎ | pods, deployments, statefulsets, daemonsets, replicasets, jobs, cronjobs |
| `t` | trigger ✎ | cronjobs |
| `c` / `u` | cordon / uncordon ✎ | nodes |

## YAML and describe views

| Key | Does |
|---|---|
| `n` / `N` | next / previous match |
| `w` / `ctrl-w` | wrap |
| `up`/`k`, `down`/`j`, `left`/`h`, `right`/`l` | scroll |
| `g`, `G`, `pageup`, `pagedown`, `ctrl-u`, `ctrl-d` | jump, page, half page |
| `c` | copy the view |
| `x` | decode or encode a secret |
| `shift-d` | diff against last-applied, and back |
| `m` | show managed fields |
| `a` | all values (Helm values) |

## Port-forwards

The `PF` column shows `Ⓕ` on pods, services and containers with an active
forward. A deployment, statefulset, daemonset or replicaset forwards to one of
its ready pods and moves to another when that pod goes away. With
`k9rs.restore_port_forwards: true`, saved forwards start again on connect.

`shift-f` reads two k9s annotations from a pod or a workload's pod template
(not from services). Their value is a comma-separated list of
`[container::][local:]port`, where `port` is a number or a port name.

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
| `c` / `s` | clear / save |
| `\|` | pipe the visible text to a command (no shell unless "sh -c" is ticked; also `:pipe`). `up` recalls earlier commands, which are kept in `state.yaml` (so do not type secrets into them) |

The `jaq` expression replaces each JSON line with what it yields (strings as
they are, other values as compact JSON); a line it yields nothing for is hidden,
and so are lines that are not JSON. `s` still saves the raw lines; `|` pipes what
is shown. To keep the view responsive, `def`, `range`, `repeat`, `while`,
`until`, `recurse`, `combinations`, `input`, `env`, `halt`, `debug` and `stderr`
are refused, lines over 32 KiB are not evaluated, at most 16 outputs are taken
per line, and a slow expression is switched off.

## Other views

| View | Keys |
|---|---|
| `:helm` | `enter` history, `v` values, `m` manifest, `n` notes, `shift-d` diff, `ctrl-d` uninstall ✎ (releases), `r` rollback ✎ (history) |
| `:xray` | `j`/`k` move, `space` collapse, `left`/`right` fold, `g`/`G` ends, `enter` open |
| `:pf` | `ctrl-d` stop the selected or marked forwards |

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
this is reported at start. `ctrl-c` cannot be taken. `$NAME`, `$NAMESPACE`,
`$CONTEXT` and `$CLUSTER` in the command stand for the selected row and the
connection. Bound hot keys are listed in `:help`.

### When a plugin or hot key wants a built-in key

k9rs has more built-in actions than k9s, so a k9s plugin can ask for a key
that k9rs already uses (for example `shift-d`, which adds a debug container on
pods). The built-in action wins by default: the plugin is skipped, a message
names it at start, and `:warnings` says how to fix it. Either

- add `override: true` to the plugin (or hot key) to take the key in the
  views it applies to; the built-in action is then not on that key there, or
- give the plugin another `shortCut`.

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

Templates support `{{ .a.b }}` and `{{ index .a.b "key" }}`. For kinds without
a built-in view the selectors see object metadata only.

## Settings and flags that change behaviour

| Setting | Does |
|---|---|
| per-context `readOnly` (`clusters/<cluster>/<context>/config.yaml`) | overrides the global `readOnly`; `--readonly` wins over both. An unreadable file means read-only |
| `k9rs.fps` | caps redraws per second (1 to 120, default 30) |
| `k9rs.sync_kubectl_context` | **modifies your kubeconfig**: switching context in k9rs sets `current-context` in the file that defines the context |
| `--refresh <seconds>` | the metrics-server poll interval (at least 1 s). Everything else is watched, so there is nothing to refresh |
| `config import --update` | lists what changed since the last import and what would be written, then asks; `--yes` skips the question |

With `sync_kubectl_context`, only the `current-context` line is rewritten
(comments and formatting are kept), atomically and under `<file>.lock`. A file
that cannot be edited that way is left alone and reported. When a file earlier
in `KUBECONFIG` sets its own `current-context`, `kubectl` keeps using that one
and k9rs says so.

## Commands

| Command | Does |
|---|---|
| `:<kind> [ns] [-n ns\|-A] [-l selector] [@context] [/filter]` | list a kind (alias, plural, kind or GVR) |
| `:ns [name[,name…]]`, `:ctx [name]` | namespaces, contexts (mark namespaces with `space`, then `enter`) |
| `:pods ns1,ns2`, `-n ns1,ns2` | several namespaces in one table |
| `:pods,svc,deploy [ns]`, `:workloads` | several kinds in one table; named groups are `k9rs.views` in `config.yaml` |
| `:history` | visited views (`enter` jumps) |
| `:aliases`, `:crd`, `:help` | aliases, custom resource definitions, help |
| `:xray <kind> [ns]` | owner tree |
| `:diff <kind>/<name> <ns\|@ctx> [<ns\|@ctx>] [-n ns]` | diff two objects |
| `:helm`, `:pf` | Helm releases, port-forwards |
| `:logs -l <selector> \| /<regex> [ns\|-A]` | follow the logs of every matching pod, including new ones; `-l` and `/regex` (on the pod name, no spaces) can be combined |
| `:readonly [on\|off]`, `:ro` | switch read-only mode (turning it off asks first) |
| `:warnings` | problems in the configuration files, with line and column |
| `:create [kind]` | template in `$EDITOR`, then server-side apply ✎ (quit unchanged to cancel) |
| `:apply <file>` | server-side apply a (multi-document) manifest ✎ |
| `:cp [ns/]pod[:container]:/path <local>`, or reversed | copy files; needs `tar` in the container ✎ |
| `:q` | quit |

Read-only mode starts on with `--readonly`, else as the context's `readOnly`
says, else as the global `readOnly`. `:readonly` changes it until the next
context switch. `--readonly` can never be switched off. A configured
`readOnly: true` (context or global) cannot be switched off from the UI unless
`K9RS_ALLOW_READONLY_OVERRIDE=1` is set.

Filters: `text` is a regex with smart case, `!text` inverts, `-l k=v` selects
labels, `-f text` (or `~text`) is fuzzy. `k9rs.default_filters` in
`config.yaml` (for example `{pods: "!Completed"}`) filters a kind when it opens.
