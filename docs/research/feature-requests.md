# k9s feature-request research (for k9rs)

## 1. Method
- Date of research: 2026-12-20. Source: GitHub Search API (`/search/issues`) for `derailed/k9s`; REST `/issues` was blocked, `gh` unusable. Raw search JSON was not committed (re-runnable with the queries below).
- Queries (100/page): `label:enhancement` sorted by reactions (5 pages = all **429** enhancement issues), same sorted by comments (page 1), all issues sorted by reactions (top 500 of 2437), `is:open` (all 55), `"feature request" in:title` (63), and keyword probes (slow/performance, memory/leak, panic/crash/hang, logs stuck/EOF, oidc/sso/exec-plugin, windows).
- Enhancement state breakdown: 279 closed/completed, 147 closed/not_planned, 3 open. **Closed != shipped**: ~34% were closed as not_planned (many via the stale bot), and several top asks (#364 JSON logs, #827 combined logs, #624 metrics charts, #1786 history) were closed not_planned — i.e. unmet demand, prime opportunities.
- Reactions: "👍" is the `+1` count; "total" includes all reaction types. Caveats: the 👍 data under-represents silent users; theme clustering is keyword-heuristic (non-exclusive) so counts are approximate; I did not open individual issue pages — summaries come from titles/metadata, so treat "Ask" lines as my reading of the title, not the full thread. Category column and summaries are mine.

## 2. Top 40 enhancement requests (ranked by total reactions, then comments)
| # | Title | 👍/total | Comments | State (reason) | Category | Ask |
|---|---|---|---|---|---|---|
| [#755](https://github.com/derailed/k9s/issues/755) | Custom columns with paths | 199/214 | 29 | closed (completed) | Columns | Custom columns from arbitrary JSON paths per resource (views.yaml) |
| [#771](https://github.com/derailed/k9s/issues/771) | Show multiple resource types without having to switch | 141/161 | 29 | closed (completed) | Views | Show several resource types in one list without switching |
| [#364](https://github.com/derailed/k9s/issues/364) | View JSON logs | 147/147 | 21 | closed (not_planned) | Logs | Pretty-print/parse JSON log lines (field extraction, levels) |
| [#605](https://github.com/derailed/k9s/issues/605) | Custom columns labels | 147/147 | 14 | closed (completed) | Columns | Custom columns from labels/annotations |
| [#658](https://github.com/derailed/k9s/issues/658) | Feature request: Easy way to copy/download files from a pod/pv to your | 85/85 | 15 | closed (completed) | Files | Copy/download files between pod/PV and local machine |
| [#827](https://github.com/derailed/k9s/issues/827) | Combined Logs: print logs of multiple containers in one view | 55/62 | 17 | closed (not_planned) | Logs | Merged log stream across multiple containers/pods |
| [#624](https://github.com/derailed/k9s/issues/624) | Feature Request: containers metrics charts | 52/61 | 8 | closed (not_planned) | Metrics | Container metrics charts/sparklines |
| [#1679](https://github.com/derailed/k9s/issues/1679) | Allow filtering for multiple namespaces at once | 45/59 | 13 | closed (not_planned) | Namespaces | Filter by multiple namespaces at once |
| [#785](https://github.com/derailed/k9s/issues/785) | Piping logs with `/` | 50/50 | 0 | closed (not_planned) | Logs | Pipe log output to external commands (grep/jq) with | |
| [#1786](https://github.com/derailed/k9s/issues/1786) | Go back and forward between visited resources | 44/49 | 11 | closed (not_planned) | Navigation | Back/forward through visited resources (browser-style history) |
| [#636](https://github.com/derailed/k9s/issues/636) | Add support for attaching ephemeral container to a pod | 43/48 | 7 | closed (not_planned) | Debug | Attach ephemeral debug containers to a pod |
| [#1001](https://github.com/derailed/k9s/issues/1001) | Enable nodeShell  by default | 42/42 | 14 | closed (not_planned) | Debug | Enable node shell by default / easier node access |
| [#625](https://github.com/derailed/k9s/issues/625) | Alter default key-bindings | 35/35 | 15 | closed (not_planned) | Keybindings | Alter default key bindings (remap) |
| [#789](https://github.com/derailed/k9s/issues/789) | Start with a specific filter | 26/33 | 6 | closed (completed) | Filters | Start with a predefined filter / saved filters |
| [#678](https://github.com/derailed/k9s/issues/678) | Ability to filter Completed pods | 29/29 | 9 | closed (not_planned) | Filters | Hide Completed/Succeeded pods easily |
| [#1841](https://github.com/derailed/k9s/issues/1841) | Helm operations enhancement | 28/28 | 28 | closed (not_planned) | Helm | Richer Helm operations (rollback, values, diff etc.) |
| [#1302](https://github.com/derailed/k9s/issues/1302) | Allow setting local timezone for viewing logs | 28/28 | 5 | closed (not_planned) | Logs | Show log timestamps in local timezone |
| [#764](https://github.com/derailed/k9s/issues/764) | Add cpu/memory requested or allocated column in node list view | 28/28 | 4 | closed (completed) | Metrics | CPU/memory requested/allocated columns on node view |
| [#1487](https://github.com/derailed/k9s/issues/1487) | Choose skin based on cluster name patterns (regex) | 20/26 | 7 | closed (not_planned) | Config | Select skin per cluster via name regex |
| [#2095](https://github.com/derailed/k9s/issues/2095) | Show used ephemeral-storage for containers | 25/25 | 2 | closed (not_planned) | Metrics | Show ephemeral-storage usage for containers |
| [#69](https://github.com/derailed/k9s/issues/69) | Feature request: port forwarding | 22/22 | 4 | closed (completed) | Port-forward | Port-forward support (shipped; early request) |
| [#3591](https://github.com/derailed/k9s/issues/3591) | Accept suggestion with enter (without having to "tab") | 0/20 | 27 | closed (completed) | UX | Accept autocomplete suggestion with Enter instead of Tab |
| [#343](https://github.com/derailed/k9s/issues/343) | Make the path to saved logs configurable | 20/20 | 10 | closed (completed) | Config | Configurable path for saved logs |
| [#319](https://github.com/derailed/k9s/issues/319) | Add option to disable Ctrl-k (delete without confirmation) | 19/19 | 17 | closed (completed) | Safety | Option to disable Ctrl-K delete-without-confirmation |
| [#1234](https://github.com/derailed/k9s/issues/1234) | Allow to use System Colors | 18/18 | 6 | closed (completed) | Theming | Use terminal/system colors |
| [#2723](https://github.com/derailed/k9s/issues/2723) | Add %CPU/R %MEM/R to node view | 18/18 | 2 | closed (not_planned) | Metrics | Add %CPU/R, %MEM/R (vs requests) to node view |
| [#2001](https://github.com/derailed/k9s/issues/2001) | Why does k9s not have the function of creating  resources? | 16/16 | 5 | closed (not_planned) | Resources | Create resources from within k9s |
| [#869](https://github.com/derailed/k9s/issues/869) | An ability to go back and forward in viewing history | 16/16 | 1 | closed (completed) | Navigation | Back/forward viewing history (dup of #1786 theme) |
| [#351](https://github.com/derailed/k9s/issues/351) | Some way to switch between multiple views that can display different d | 15/15 | 9 | closed (not_planned) | Views | Multiple switchable views/tabs with different data |
| [#2042](https://github.com/derailed/k9s/issues/2042) | I really like k9s, how can I buy k9s shirts | 9/15 | 1 | closed (completed) | ? | ? |
| [#12](https://github.com/derailed/k9s/issues/12) | Feature Request: Quick Scale | 14/14 | 5 | closed (completed) | Resources | Quick scale |
| [#969](https://github.com/derailed/k9s/issues/969) | Question: Ability to create new resources | 14/14 | 3 | closed (not_planned) | Resources | Create new resources |
| [#1318](https://github.com/derailed/k9s/issues/1318) | Ability to remap Kill command | 13/13 | 4 | closed (not_planned) | Keybindings | Remap Kill command |
| [#1512](https://github.com/derailed/k9s/issues/1512) | Feature request: kubectl explain | 13/13 | 4 | closed (not_planned) | Resources | kubectl explain-style schema docs |
| [#485](https://github.com/derailed/k9s/issues/485) | Support of kube-state-metrics? | 13/13 | 2 | closed (not_planned) | Metrics | kube-state-metrics support |
| [#2097](https://github.com/derailed/k9s/issues/2097) | support "debug" features of kubectl (attach ephemeral containers, and  | 12/12 | 10 | closed (completed) | Debug | kubectl debug features: ephemeral containers, node shell |
| [#1000](https://github.com/derailed/k9s/issues/1000) | TOP like sort shortcuts. | 12/12 | 5 | closed (not_planned) | Sorting | top-like sort shortcuts |
| [#1359](https://github.com/derailed/k9s/issues/1359) | k9s config.yaml does not persist config for multiple k8s clusters | 11/11 | 9 | closed (completed) | Config | Per-cluster config persistence bug/ask |
| [#2016](https://github.com/derailed/k9s/issues/2016) | Allow a way to customize what "Enter" (and other custom shortcuts) do  | 11/11 | 2 | closed (not_planned) | CRDs | Customize Enter/custom shortcuts per CRD |
| [#1037](https://github.com/derailed/k9s/issues/1037) | Show cluster name in terminal title | 11/11 | 2 | closed (not_planned) | UX | Show cluster name in terminal title |

Notes: #1786 and #869 are the same ask (history navigation); #625/#1318/#1391 (remap keys) all recur; #658 file copy was closed as completed (I did not verify what shipped). #2042 (T-shirts) and #3591 (autocomplete w/ Enter, 20 total, 0 👍 — mostly reaction types other than 👍, likely a regression complaint) are not real feature signals.

## 3. Themes across all 429 enhancement issues
Counts are non-exclusive keyword matches over title+labels (approximate); representatives are hand-picked from retrieved issues.

| Theme | ~Issues | Representative issues |
|---|---|---|
| Keybindings / navigation / views | ~115 (inflated by loose matching) | #625, #1318, #1786, #869, #351 (multiple views), #1430 (tabs, non-enhancement label), #247 (fuzzy finder), #659 (completion) |
| Custom columns / sorting / filtering / search | ~67 | #755, #605, #398, #59, #1000, #789, #678, #1679, #73 |
| Config / skins / theming | ~57 | #1487, #1234, #1359, #1195, #1037, #637 (disable emoji), #374 (hide footer) |
| Multi-namespace / multi-cluster / contexts | ~56 | #771, #1679, #1487, #351, #111 (kubectx compat), #4480 (open: multi-context view) |
| Logs UX | ~40 | #364, #827, #785, #1302, #343, #73, #1229 |
| Resource editing / create / delete / scale / safety | ~40 | #12, #2001, #969, #603 (set image), #319, #87, #1016, #2819, #353 (mark & restrict) |
| Events / describe / yaml / explain | ~34 | #1512, #784 (events view), #73 |
| Port-forward / exec / shell / debug | ~32 | #69, #227, #636, #1001, #2097, #1429, #3224 |
| Mouse / clipboard / export / files | ~28 | #658, #343, #1229 |
| CRDs / plugins / extensibility | ~25 | #2016, #690 (Knative), #204 (dynamic discovery), #1466 (Starboard), #668 (gimme-aws-creds) |
| Metrics / graphs / usage | ~21 | #624, #764, #2095, #2723, #485, #124, #3830 |
| Performance / large clusters | ~20 | #1462 (13k pods), #658, #903 |
| Install / packaging / Windows | ~18 | #973 (flatpak), #657/#2404 (auto-update), #2261 |
| Helm / GitOps | ~9 | #1841, #1023, #1146 |
| Auth / RBAC / proxy | ~9 | #825 (proxy), #11 (OIDC), #768, #371 |
Roughly 60 issues fit none cleanly (e.g. #1231 jump pod→node, #163 node role column, #3267 empty-state message, #1607 start in errors mode).

## 4. Recurring pain points / bugs revealing design flaws
From the most-reacted non-enhancement issues and keyword probes:
- **Log streaming correctness**: #1228 (83 👍/total; "does not show complete pod logs"), #1507 (show full log), #994 (oldest part not shown), #901 (stuck at "Waiting for logs"), #1399 (Stream closed EOF, 45 comments), #4366 (open: log view empty after filter/refresh), #1705/#4337 (slow horizontal scroll). → Needs a proper bounded ring buffer + backpressure + reconnect/`since` resume, with horizontal scroll and wrap as first-class.
- **Connection / startup fragility**: #2465 (panic "no client connection detected", 69), #3566 (can't switch context after upgrade), #2651 ("Plugins load failed" when no current context), #2677 (no connection for cached dial, EKS), #724 (can't start without list-namespaces permission), #2687 (namespace-only RBAC), #3730 (stale auth shows misleading 'command not found'), #2694, #2048 (hangs on MFA prompt), #1567 (segfault refreshing Azure token), #829 (multi-file KUBECONFIG). → Start degraded-but-usable with limited RBAC; surface real errors; async auth with timeouts; never block the UI on exec plugins.
- **Large-cluster performance / API load**: #1462 (13k pods slow), #1715 (reduce apiserver load), #2209 (configurable metrics refresh), #3603 (Too large resource version), #4475/#4402 (open: events in all namespaces hangs UI; wait a full refresh after informer sync), #4375 (Helm view downloads every revision on each refresh — GBs), #4248 (secrets list fetches full objects; should be metadata-only), #4274 (CRDs created after start never picked up). → Shared watch/informer cache, metadata-only list for secrets, virtualised tables, diffed rendering, watch-based not poll-based.
- **Sorting/metrics bugs**: #3793 (open, 24 👍, sort by CPU/MEM broken in pod view), #4423 (sort ignores fractional quantities like 250m), #4449 (percentage rounding), #2196 (wrong CPU limit with partial limits), #2579. → Use typed `Quantity` values, not strings, for sort/aggregate.
- **Terminal/UI robustness**: #4425 (100% CPU hang after edit when terminal resized), #4240 (terminal freeze), #459 (iTerm2 trackpad scroll), #1076 (mousewheel), #4285 (hex colors reduced to 256 under tmux), #4379 (copy from YAML corrupts brackets), #4292 (pasted text triggers scale dialog, huge replicas — a safety bug). → Robust external-editor suspend/resume, truecolor detection, bracketed paste handling.
- **Config footguns**: #4465 (views.yaml columns applied to another resource with name-prefix match), #4321/#4319 (panic on empty config/alias values), #4234 (7 community plugins conflict with built-in keys), #1195 (state persisted in config). → Strict schema validation with good errors, separate state from config, plugin key-conflict detection.
- **Destructive-action safety**: #44, #87, #319, #1121, #146 (Ctrl-D/K delete too easy), #1016, #2819 (default force-delete grace-period=0), #4478 (rollback allowed in read-only), #2613 (toggle read-only in UI). → Typed-name confirmation for dangerous ops; per-context read-only enforced uniformly.
- **Distribution friction**: #1289/#1390/#2128/#2712/#4236 (brew deprecation, PPA, snap), #1697 (winget). → Ship static musl binaries and package formats from day one.
- **Secrets UX**: #1017 (open, 45 👍; edit/view secrets without manual base64), #4080 (decoded secrets in yaml view).

## 5. Recommendations for k9rs
### P0 (table stakes + biggest unmet demand)
1. **Custom columns from JSONPath/labels/annotations, per resource** (#755, #605, #398) — most-reacted ask; make it declarative and ship good defaults. Also fix quantities-as-typed-values sorting (#3793, #4423, #1000).
2. **Unified/multi-resource and multi-namespace views** (#771, #1679, #4480, #351) — multi-namespace filter, mixed-kind lists, later multi-context aggregation.
3. **Best-in-class logs**: JSON log parsing/field filtering (#364), merged multi-container/pod streams (#827), pipe to external command (#785), local timezone (#1302), full history with ring buffer & reliable reconnect (#1228, #1399), fast horizontal scroll (#1705, #4337), configurable save path (#343), ripgrep-style search/highlight (#73).
4. **Resilient, async connectivity and auth** (#2465, #3566, #724, #2687, #3730, #2048, #829): limited-RBAC mode, exec-plugin auth with timeouts, honest error messages.
5. **Performance architecture**: shared watch cache, metadata-only lists for secrets, virtual scrolling, no polling storms (#1462, #4248, #4375, #1715, #4402).
6. **Safe-by-default destructive ops and per-context read-only** (#319, #87, #1016, #2819, #2613, #4478, #4292).
7. **Fully remappable keybindings, with a vim/emacs preset and command palette** (#625, #1318, #1391, #4231, #4241, #247).
### P1 (differentiators)
8. **Back/forward history & tabs/split panes** (#1786, #869, #1430, #351).
9. **Debug workflow**: ephemeral containers, node shell on by default (with clear RBAC requirements), exec/attach (#636, #1001, #2097, #1429, #3224).
10. **File copy/download pod↔local** with progress (#658) and port-forward manager listed from services (#69, #4299, #4398 IPv6).
11. **Metrics**: sparklines/charts for pod/container/node, requested vs allocated/% of requests, ephemeral-storage, GPU (#624, #764, #2723, #2095, #2846, #485).
12. **Create/edit resources, quick scale, set image, rollback, decoded secret editing** (#2001, #12, #603, #1077, #1017).
13. **Per-cluster skins/config and system-colour theme; truecolor-correct** (#1487, #1234, #4285, #4392).
14. **Saved/default filters, hide completed pods, fuzzy find, strict name filter** (#789, #678, #247, #4199).
15. **Helm**: failed/pending releases, history/values/diff/rollback without GB-scale fetching (#1841, #1023, #1146, #4375).
### P2 (nice-to-have / later)
16. kubectl-explain-style schema browser (#1512); events-by-resource (#1678, #784); owner/relationship jumps (#1231).
17. CRD-specific actions/columns and dynamic discovery incl. hot-reload of new CRDs (#2016, #204, #4274, #4089); Knative/Gateway API (#690, #4271).
18. Auto-update, flatpak/winget/snap/static builds (#657, #973, #1697).
19. Cluster-name in terminal title, kubectx compat, namespace favorites (#1037, #111, #4019).
20. Proxy/OIDC niceties (#825, #11), i18n (#537), accessibility, mouse double-click (#4377).
