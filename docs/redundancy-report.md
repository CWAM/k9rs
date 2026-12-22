# Redundancy report

The first systematic redundancy pass ([ADR-0008](adr/0008-redundancy-gates.md)).

## Numbers

`npx jscpd@4 crates --config .jscpd.json` (tests directories excluded, inline
`#[cfg(test)]` modules included):

| Settings | Clones | Duplicated lines | Duplicated tokens |
|---|---|---|---|
| Gate (`--min-tokens 70`), before | 3 | 26 (0.07 %) | 295 (0.08 %) |
| Gate (`--min-tokens 70`), after | 1 | 9 (0.02 %) | 95 (0.02 %) |
| Stricter (`--min-tokens 50 --min-lines 6`), after | 8 | 62 (0.15 %) | 741 (0.19 %) |

Net change in non-test source lines from this pass: 119 fewer.
The "after" numbers include the wave6/docs and wave6/wire code; wave6/nav landed later.

The CI threshold (`JSCPD_THRESHOLD`) went from 1 % to 0.1 %. It may only be lowered.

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

## Removed as dead

* `k9rs_helm::rows::row_time`, `ReflectorManager::reset_forbidden`,
  `pf::forward_dialog`: no callers.
* The `_Applied` type alias in `ops/apply.rs` (`#[allow(dead_code)]`).
* Unused dependencies: `futures` (fakeapi), `http` and `k8s-openapi` (mcp), `serde` and
  `shell-words` (bin).

## Kept on purpose

| What | Why |
|---|---|
| `portforward::pod_is_ready` vs the pod status functions | Different question (may this pod take a forward?) on a typed `Pod`; only the `Ready` condition scan overlaps, and sharing it needs a new `kube → resources` edge. |
| `managedFields` removal in `ops/apply.rs` | `k9rs-kube` does not depend on `k9rs-resources`; it is part of preparing a write, not of display. |
| Event time in `funcs/misc.rs` (`LAST SEEN`) vs `fetch::event_time` | **Still overlapping.** `k9rs-resources` and `k9rs-kube` cannot see each other; the owner would have to be `k9rs-core`. |
| `:pulses` pod phase and "deployment ready" counts | Coarser questions than the `STATUS` and `READY` cells. |
| Service → pod match in `tree.rs` | A map subset test, not selector parsing. |
| `secret.rs` (decode), mcp `sanitize.rs` (redact), helm payload decoding | Three different operations on base64 data. |
| `shell.rs` raw mode | Raw mode for a remote shell without the alternate screen; `k9rs_tui::terminal` owns the app's screen. |
| Kubeconfig paths: `Kubeconfigs::from_env`/`load`, `import::resolve_kubeconfigs` and `$KUBECONFIG` scan | **Still overlapping.** `k9rs-kube` and `k9rs-config` cannot see each other; a shared owner needs a decision on which layer expands patterns. |
| Adapters from `PodMetrics` in `live.rs` and mcp `read.rs` | `k9rs-resources` cannot name `k9rs-kube` types. |
| The clone in `root.rs` tests, and the remaining ones under the stricter settings | Below the gate or in files under concurrent change. |
| `#[allow(dead_code)]` on the view task guard in `controller.rs` | The field is held for its `Drop`. |
| Unused `pub` setters in `k9rs-tui` (`LogView::with_keymap`, `set_picker_hint`, `is_json_pretty`, `ViewStack::pop_to_root`, `TableView::set_title`), `FakeServer` request `query_pairs` | Small API of widgets and test support that are still being wired. Recheck next pass. |
| `#![allow(dead_code)]` in `k9rs-kube/tests/common` | Each test binary uses a subset of the helpers. |

## Next pass

* Give kubeconfig discovery one owner.
* Move event time into `k9rs-core`.
* `xtask/` is outside the jscpd scan.
