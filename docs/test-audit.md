# Test-suite audit

See "Test-suite audit before the first release" in [BACKLOG.md](BACKLOG.md). Step 1 (this
page) is a baseline and a mechanical consolidation that changes nothing about what is
tested. The cuts come afterwards, and are measured against these numbers.

## How it was measured

2 CPU cores, rustc 1.97.0, Linux, nothing else running. Unless noted:

```sh
export CARGO_TARGET_DIR=<private dir> CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
cargo clean && time cargo xtask ci                      # clean CI wall time
du -sh "$CARGO_TARGET_DIR"                              # right after it
time cargo test --workspace                             # warm test step, run twice
cargo test --workspace -- --list --format terse         # test counts
# per-test times: libtest's --report-time, enabled for the test processes only
K9RS_PTY_NO_BUILD=1 cargo test --workspace \
  --config 'target.x86_64-unknown-linux-gnu.runner=["env","RUSTC_BOOTSTRAP=1"]' \
  -- -Z unstable-options --report-time
```

Line coverage, including the PTY tests (`cargo install cargo-llvm-cov --locked`, 0.9.4).
The `llvm-tools-preview` rustup component is not downloadable here, so this uses the
distribution's LLVM 20 (`apt-get install llvm-20`), which reads rustc 1.97's profiles.
Save as `cov.sh` and run `bash cov.sh <workspace> <private dir>/llcov <out.json>`:

```sh
set -euo pipefail
cd "$1"
export CARGO_TARGET_DIR="$2" CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export LLVM_COV=/usr/lib/llvm-20/bin/llvm-cov LLVM_PROFDATA=/usr/lib/llvm-20/bin/llvm-profdata
rm -rf "$CARGO_TARGET_DIR"; mkdir -p "$CARGO_TARGET_DIR"
source <(cargo llvm-cov show-env --sh --no-cfg-coverage)
# Counters are memory-mapped (%c), so processes the tests kill still count.
export RUSTFLAGS="-Cllvm-args=-runtime-counter-relocation"
export LLVM_PROFILE_FILE="$CARGO_TARGET_DIR/cov-%p-%m%c.profraw"
cargo build -p k9rs
# The PTY harness clears the environment of k9rs; this restores the profile path.
printf '#!/bin/sh\nLLVM_PROFILE_FILE="%s" exec "%s" "$@"\n' \
  "$LLVM_PROFILE_FILE" "$CARGO_TARGET_DIR/debug/k9rs" >"$CARGO_TARGET_DIR/k9rs-cov"
chmod +x "$CARGO_TARGET_DIR/k9rs-cov"
K9RS_BIN="$CARGO_TARGET_DIR/k9rs-cov" cargo test --workspace
cargo llvm-cov report --json --summary-only --output-path "$3"
```

Lines under `tests/` are not counted, so moving test files does not change the denominator.

A second, independent figure without `k9rs-e2e` (cargo-tarpaulin 0.39.0, ptrace engine).
Adding e2e with `--follow-exec` failed ("Attempting to handle tarpaulin being signaled").

```sh
env -u CARGO_TARGET_DIR -u CARGO_PROFILE_DEV_DEBUG -u CARGO_PROFILE_TEST_DEBUG \
  cargo tarpaulin --workspace --exclude k9rs-e2e --skip-clean --engine ptrace --timeout 300 \
  --target-dir <private dir>/tarp --out Json --output-dir <dir>
```

## Baseline (62622f4)

| Metric | Value |
|---|---|
| Tests | 1095 (1089 run, 6 ignored): 712 unit, 379 integration, 4 doc |
| of which PTY (`k9rs-e2e/tests/pty_*`) | 165 |
| Integration-test files | 49 |
| Test executables | 66 (17 unit, 49 integration), plus 13 doc-test runs |
| insta snapshot files | 67 |
| `cargo xtask ci`, clean | 345 s |
| `cargo test --workspace`, warm | 159 s / 163 s (test execution itself: 111 s) |
| Target dir after CI | 4.1 GiB (4 343 417 353 bytes) |
| Line coverage (llvm-cov, all tests) | 90.77 % |
| Line coverage (tarpaulin, without e2e) | 76.47 % |

The warm test step spends about 50 s compiling: the PTY harness runs `cargo build -p k9rs`,
which resolves different features from `--workspace` and rebuilds `ring`, `rustls` and
dependants each time. This predates the audit and is not changed by it.

The source has 1091 `#[test]`/`#[tokio::test]` attributes (including those inside
`proptest!`; no rstest or other test macros); with 4 doc tests that is the 1095 listed.

| Crate | Unit | Integration | Doc | Total | Test files | Snapshots |
|---|---:|---:|---:|---:|---:|---:|
| k9rs | 167 | 36 | 0 | 203 | 5 | 0 |
| k9rs-config | 21 | 22 | 0 | 43 | 3 | 0 |
| k9rs-core | 33 | 0 | 0 | 33 | 0 | 0 |
| k9rs-e2e | 3 | 174 | 0 | 177 | 25 | 0 |
| k9rs-fakeapi | 5 | 11 | 1 | 17 | 1 | 0 |
| k9rs-filter | 71 | 0 | 1 | 72 | 0 | 0 |
| k9rs-helm | 0 | 17 | 0 | 17 | 1 | 5 |
| k9rs-kube | 72 | 69 | 0 | 141 | 8 | 1 |
| k9rs-mcp | 5 | 24 | 1 | 30 | 3 | 0 |
| k9rs-plugin | 26 | 3 | 0 | 29 | 1 | 0 |
| k9rs-resources | 77 | 23 | 0 | 100 | 2 | 31 |
| k9rs-testkit | 3 | 0 | 0 | 3 | 0 | 0 |
| k9rs-tui | 210 | 0 | 1 | 211 | 0 | 30 |
| xtask | 19 | 0 | 0 | 19 | 0 | 0 |

### Line coverage by crate (%)

| Crate | llvm-cov, all tests | tarpaulin, without e2e |
|---|---:|---:|
| k9rs | 90.88 | 54.32 |
| k9rs-config | 89.60 | 90.21 |
| k9rs-core | 98.05 | 96.55 |
| k9rs-e2e | 36.75 | - |
| k9rs-fakeapi | 84.71 | 79.43 |
| k9rs-filter | 99.06 | 97.61 |
| k9rs-helm | 95.53 | 95.28 |
| k9rs-kube | 92.94 | 90.54 |
| k9rs-mcp | 93.45 | 90.58 |
| k9rs-plugin | 97.09 | 91.16 |
| k9rs-resources | 95.11 | 93.20 |
| k9rs-testkit | 94.47 | 92.38 |
| k9rs-tui | 93.97 | 84.76 |
| xtask | 47.39 | 36.67 |
| TOTAL | 90.77 | 76.47 |

### Slowest test binaries (seconds)

pty_pf 12.3, pty_mixed 11.5, pty_exec 9.6, pty_helm_xray_diff 7.3, pty_config 7.1,
pty_backlog 5.6, pty_views 2.9, pty_nav 2.8, api 2.5, pty_wire 2.2, pty_gaps 2.1, pty_live 2.0.

### Slowest 25 tests

Two test threads, so a time includes some contention.

| Seconds | Test |
|---:|---|
| 10.44 | `pty_pf::pods_and_containers_with_a_forward_are_marked_until_it_stops` |
| 10.33 | `pty_mixed::pod_and_node_rows_show_usage_and_deleted_rows_go` |
| 5.45 | `pty_pf::a_deployment_forward_moves_to_another_pod_when_its_pod_goes` |
| 4.78 | `pty_config::a_reactive_config_reshapes_open_tables_and_rebinds_keys` |
| 4.41 | `pty_exec::ctrl_c_ends_a_credential_plugin_that_ignores_it` |
| 3.81 | `pty_backlog::syncing_the_context_does_not_reload_the_session` |
| 2.45 | `pty_exec::an_enabled_node_shell_creates_a_pod_and_removes_it` |
| 2.45 | `pty_exec::shift_d_on_a_node_debugs_it_and_removes_the_pod` |
| 2.42 | `pty_exec::sigterm_during_a_node_shell_deletes_its_pod` |
| 2.38 | `pty_exec::ctrl_c_at_a_credential_prompt_ends_the_plugin_not_k9rs` |
| 2.26 | `pty_config::a_live_view_follows_the_object` |
| 2.25 | `pty_config::pod_counting_can_be_disabled` |
| 2.02 | `api::watch_replays_then_follows_and_reports_gone` |
| 1.96 | `pty_live::a_large_list_shows_its_first_screen_and_then_every_row` |
| 1.84 | `pty_helm_xray_diff::yaml_view_diffs_against_last_applied` |
| 1.41 | `k9rs_filter::tests::bulk_filter_100k` |
| 1.31 | `workflows::a_cancelled_upload_leaves_the_old_file_and_no_temporary_one` |
| 1.29 | `helm::big_index_does_not_decode` |
| 1.27 | `reflector::gone_triggers_relist` |
| 1.24 | `pty_helm_xray_diff::history_returns_to_helm_pages_and_matching_logs` |
| 1.22 | `pty_gaps::kubeconfig_changes_are_picked_up_without_leaving_the_view` |
| 1.11 | `pty_helm_xray_diff::xray_shows_the_owner_chain_with_guides` |
| 1.07 | `actions::keys_typed_before_the_dialog_appears_do_not_reach_the_table` |
| 1.01 | `api::an_object_leaving_or_entering_the_selector_is_deleted_or_added` |
| 0.88 | `pty_rbac_views::a_mixed_view_leaves_out_what_may_not_be_listed_until_it_may` |

## After consolidation (3112c42)

Each crate's integration tests are now one binary, `tests/it/main.rs`, with a module per
former file (crates with a single file are unchanged). The harness listing has the same
1095 names as before, reading a former file name as the module name. Snapshot files moved
to `tests/it/snapshots/` with an `it__` prefix, contents unchanged. Three identical PTY
helpers moved to `k9rs-e2e/tests/it/util.rs`. No test needed serializing: none of them
changes process-wide state.

| Metric | Baseline | After |
|---|---|---|
| Tests (PTY among them) | 1095 (165) | 1095 (165) |
| Integration-test executables | 49 | 9 |
| Test executables | 66 | 26 |
| Integration-test files | 49 | 49 (modules) |
| Snapshot files | 67 | 67 |
| Target dir after CI | 4.1 GiB (4 343 417 353 bytes) | 3.2 GiB (3 372 112 685 bytes) |
| Line coverage (llvm-cov, all tests) | 90.77 % | 90.79 % |
| Line coverage (tarpaulin, without e2e) | 76.47 % | 76.46 % |
| `cargo xtask ci`, clean | 602 s | 519 s |
| `cargo test --workspace`, warm, two runs | 267 s / 222 s | 193 s / 199 s |
| of which test execution | 157 s / 137 s | 118 s / 128 s |

### About the times

The machine's speed changed between sessions, so the two time rows and the execution row
were measured again for both trees, back to back on one machine; compare only within this
table. Earlier in the audit the same steps took: clean CI 345 s before and 300 s after,
warm tests 159 s / 163 s before and 130 s after. For the cuts, re-measure the starting point
on the same machine.

The slowest tests are unchanged (the same PTY tests, with times within noise).

### One pre-existing flaky test

`pty_mixed::editing_a_metadata_watched_mixed_row_opens_the_whole_object` times out with
"the editor ran". Run alone it failed 5 of 60 times on the unchanged tree (62622f4) and 3 of
40 times after consolidation; it also failed two full-suite runs after consolidation. The
likely cause, from reading the test: it waits for "Secret" and then presses `e` without
waiting for the filtered ConfigMap row, as `wait_for_row` in the same module does. It is
left as it was, for the audit to fix.
