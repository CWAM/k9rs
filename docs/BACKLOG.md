# Backlog

Open items collected from the build agents' reports through wave 6 (2026-12-22).
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Bugs and unreachable features

- **Set image is unreachable.** `i` does nothing: no descriptor in `crates/k9rs-resources/descriptors/builtin.yaml` has the `set_image` capability.
- **Rollback on ReplicaSets is unreachable.** The action lists ReplicaSets, but their descriptor lacks the `rollback` capability.
- **Config read but not applied:** `hotkeys.yaml`, `jumps.yaml`, per-context `readOnly`, `k9rs.keymap`, `k9rs.fps`, `k9rs.sync_kubectl_context`.
- **Flags accepted but no effect:** `--refresh` (the app is watch-driven; remove or repurpose), `k9rs config import --update` (should show a diff via `diff_since_lock`).
- **Namespace persistence:** the controller's `persisted_namespace`/`persist_namespace` should use `StateFile::context` and `StateFile::update` (names with `:` or `/`, and write safety).
- **Logs:**
  - Workload logs with no pods stay at "connecting" instead of saying no pods match.
  - Scrolling with hidden (filtered) lines steps over invisible entries.
  - `FilterSpec::matches` ignores labels, so `app=web` in a log view matches every line.
- **Plugins:**
  - An `override: true` plugin on a key the table itself binds (sort, movement) never fires (now also `shift-o`, `shift-left`, `shift-right`).
  - User hotkeys don't override action keys.
- **Exec:**
  - On Windows the stdin reader thread swallows the first key after a session.
  - A node-shell pod is left behind if k9rs is killed mid-session.
  - Restored forwards show an empty CONTAINER column.
- **Multi-namespace views:**
  - The RBAC badge and pod metrics ask cluster-wide, which is wrong for namespace-only users.
  - Helm, xray, diff and pulses ignore the namespace selection.
- **Palette:** opening it can block the controller for up to 2 s while it lists namespaces.

## Performance (see `docs/performance.md`)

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
- **XRay:** actions on tree nodes, ephemeral/claim-template PVC links, and children of custom resources.
- **Port-forward:** annotation auto-forwards (`k9scli.io/auto-port-forwards`); service, workload, restore and resize paths are untested in the app.
- **Logs:**
  - pod-table CPU sparklines (`k9rs.sparklines`);
  - persisted pipe history;
  - a test for the interactive pipe mode;
  - a PTY test for the `P` source list.
- **Pulses:** the pods tile should open a phase-filtered list.
- **Drain:** a cancel handle.
- **Editor:** keep the draft on a cancelled or rejected edit.
- **Plugins:** warn about `bash -c` plugins that substitute `$INPUT_*` unescaped.
- **Theme:** DetailView, chrome and prompt don't use all theme styles (`border*`, `title*`, `dialog*`).
- **Phase 1 leftovers** *(unverified)*:
  - config validation errors shown in the UI;
  - exec-credential MFA prompt passthrough;
  - limited-RBAC degraded mode beyond the badge;
  - live kubeconfig reload.
- **Phase 4 (ROADMAP):**
  - merged multi-cluster views;
  - GitOps status;
  - security report CRDs;
  - event retention;
  - JSON-RPC plugins;
  - optional AI assistant panel.

## Redundancy (ADR-0008)

See `docs/redundancy-report.md`. Open owners to decide:

- `event_time` is still in `k9rs_resources::funcs` and `k9rs_kube::fetch` (suggested owner: `k9rs-core`).
- Kubeconfig path expansion overlaps between `k9rs-kube` and `k9rs-config`.
- `pod_is_ready` stays in `portforward.rs` (moving it would add a kube→resources edge).
- Unused TUI setters.

## Test and infrastructure

- **Never run against a real cluster:** the kind e2e (`cargo xtask e2e`), the KWOK bench (`cargo xtask bench`), and the macOS and Windows CI matrix. The first real runs are the maintainer's. The vendored metrics-server manifest (v0.7.2) was written from memory; verify it.
- **e2e RBAC test:** should assert a distinct Forbidden connection state; the reflector reports `Failed("forbidden: …")` now.
- **fakeapi:** no controllers (deleted pods aren't recreated), no list paging, label-selector changes don't emit watch events.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
