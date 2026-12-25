# Redundancy report

The first systematic redundancy pass ([ADR-0008](adr/0008-redundancy-gates.md)).

## Numbers

`npx jscpd@4 crates --config .jscpd.json` (tests directories excluded, inline
`#[cfg(test)]` modules included):

| Settings | Clones | Duplicated lines | Duplicated tokens |
|---|---|---|---|
| Gate (`--min-tokens 70`), first pass before | 3 | 26 (0.07 %) | 295 (0.08 %) |
| Gate (`--min-tokens 70`), now | 0 | 0 | 0 |
| Stricter (`--min-tokens 50 --min-lines 6`), now | 7 | 60 (0.1 %) | 636 (0.11 %) |

The CI threshold (`JSCPD_THRESHOLD`) went from 1 % to 0.1 % and then 0.05 %. It
may only be lowered.

jscpd finds copied token runs. Most of what follows was written twice in different
words, which it cannot see; those were found by searching for each concept.

## Consolidated

| Duplicate | Copies | Owner now |
|---|---|---|
| Selector object → selector string | `drill.rs`, `portforward.rs`, `funcs/util.rs` | `k9rs_filter::selector_string` |
| Flat label map → `k=v,…` | `portforward.rs`, `funcs/util.rs` | `k9rs_filter::equality_selector` |
| `metadata.labels` → map | `drill.rs`, `descriptor.rs`, `tree.rs` | `k9rs_filter::labels_of` |
| Label selector parser and matcher | `k9rs-fakeapi/select.rs` | `k9rs_filter::LabelSelector` |
| Raw JSON GET | `k9rs-mcp/cluster.rs`, `fetch.rs`, `discovery.rs`, `cluster.rs` (events) | `k9rs_kube::fetch::get_json` (and crate-private `get_text`) |
| Events by involved object, and their ordering | bin `cluster.rs` + `controller.rs`, mcp `read.rs` | `k9rs_kube::fetch::list_events` |
| `SelfSubjectAccessReview` construction | `rbac.rs`, mcp `read.rs` | `k9rs_kube::rbac::review_access` |
| Metrics → `MetricsSample` and object keys | bin `live.rs`, mcp `read.rs` | `k9rs_resources::{MetricsSample::parse, pod_usage, node_usage}` |
| Removing `managedFields` for display | `controller.rs`, mcp `sanitize.rs` | `k9rs_resources::strip_managed_fields` |
| Age formatting | `k9rs-fakeapi/table.rs` | `k9rs_core::value::format_age` |
| Service and container port cells | `funcs/net.rs`, `funcs/pod.rs` | `funcs::util::port_label` |
| Event timestamp for `:pulses` warnings | `pulses.rs` | `k9rs_kube::fetch::event_time` |
| Parsing usage quantities for `:pulses` | `pulses.rs` | `k9rs_resources::MetricsSample::parse` |
| Splitting a command line into words | `pipe.rs` (`shell-words` crate), `k9rs-plugin` | `k9rs_plugin::split_words` |
| Test environment lookup closure | `editor.rs`, `clipboard.rs` | `testutil::env_of` |

`ReflectorManager::subscribe_metadata_selected` is new: the Helm views now ask the
API server for `owner=helm` secrets only, not the metadata of every secret.

### Behaviour differences

* Describe now orders events by the latest of `series.lastObservedTime`,
  `lastTimestamp`, `eventTime` and creation time (the MCP server's rule). It used to
  compare `lastTimestamp`/`eventTime` as strings.
* Selector strings list `matchLabels` sorted by key everywhere.
* The fake API server selects nothing for a selector that does not parse. It used
  to ignore the bad part. Its `Table` ages now match the client's format.
* The log pipe no longer treats a `#` word as the start of a comment.
* A malformed selector object (unknown operator) renders as empty in a `SELECTOR` cell.

## Consolidated in the second pass

| Duplicate | Owner now |
|---|---|
| Event time (`LAST SEEN` vs `event_time`; the column lacked `firstTimestamp`) | `k9rs_core::event_time` |
| `~` expansion (kubeconfig, config import, screen dumps, `:cp`) | `k9rs_core::fs::expand_home` |
| Kubeconfig pattern expansion (`import::resolve_kubeconfigs` had no caller) | `k9rs_kube::Kubeconfigs::load` |
| Smart case (`k9rs-tui/search.rs` vs the filter) | `k9rs_filter::find_literal` |
| Filling in `apiVersion`/`kind` (mcp, diff view, reflector, controller) | `k9rs_core::json::fill_type_meta` |
| `(namespace, name)` identity | `k9rs_core::json::identity` |
| Temp file then rename (state, kubeconfig sync, two discovery caches) | `k9rs_core::fs::write_atomic` |
| Object → YAML (helm, diff, editor) | `k9rs_core::json::to_yaml` |
| `str_at` | `k9rs_core::json::str_at` |
| Read-only and Running check (shell, debug) | `bin::shell::running_pod` |

Behaviour differences: `LAST SEEN` falls back to `firstTimestamp`; the debug
dialog's "not running" message now names the phase; cache and state files are
synced before the rename and their temporary names are unique per write.

## Removed as dead

* First pass: `k9rs_helm::rows::row_time`, `ReflectorManager::reset_forbidden`,
  `pf::forward_dialog`, the `_Applied` alias, and unused dependencies.
* Second pass: `ViewStack::pop_to_root`, `Shell::reset_views`,
  `LogView::{with_keymap, set_picker_hint, is_json_pretty}` (and the picker hint
  they fed), `TableView::set_title`, `Keymap::bound_keys`, `Theme::light`,
  `ReflectorManager::is_cluster_wide_forbidden`, `ApiResourceInfo::watchable`,
  `Views::get_exact`, `split_view_key`, `import::resolve_kubeconfigs` (and the
  `globset` dependency), `parse_config`, `OwnerGraph::orphans`,
  `InputSpec::env_key`, `live::metrics_set`.

## Kept on purpose

| What | Why |
|---|---|
| `portforward::pod_is_ready` vs the pod status functions | Different question (may this pod take a forward? running, ready and not being deleted) on a typed `Pod`. Moving it to `k9rs-resources` would add a `kube → resources` edge for a few lines. |
| `managedFields` removal in `ops/apply.rs` | `k9rs-kube` does not depend on `k9rs-resources`; it is part of preparing a write, not of display. |
| `event_first_seen` in `funcs/misc.rs` | A different question from `event_time`. |
| `mcp::read::to_yaml` | Reports a serialisation error to the client instead of falling back to JSON. |
| `tree.rs` `str_at(value, key)` | Owned value by key, private to the tree builder. |
| `:pulses` pod phase and "deployment ready" counts | Coarser questions than the `STATUS` and `READY` cells. |
| Service → pod match in `tree.rs` | A map subset test, not selector parsing. |
| `secret.rs` (decode), mcp `sanitize.rs` (redact), helm payload decoding | Three different operations on base64 data. |
| `shell.rs` raw mode | Raw mode for a remote shell without the alternate screen; `k9rs_tui::terminal` owns the app's screen. |
| Adapters from `PodMetrics` in `live.rs` and mcp `read.rs` | `k9rs-resources` cannot name `k9rs-kube` types. |
| Inspection accessors used only by tests (`is_wrapped`, `current_match`, `visible_names`, `subscriber_count`, `active_pollers`, `decode_count`, …) | Tests observe state through them. |
| The clones under the stricter settings | Below the gate. |
| `#[allow(dead_code)]` on the view task guard in `controller.rs` | The field is held for its `Drop`. |
| `#![allow(dead_code)]` in `k9rs-kube/tests/common` | Each test binary uses a subset of the helpers. |

## Next pass

* `xtask/` is outside the jscpd scan.
* There is no unused-public-item gate; this sweep was a script over `pub` items
  with no caller outside test code.
