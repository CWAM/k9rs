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

## PTY cuts

The 165 PTY tests are now 62 user-flow scenarios (`k9rs-e2e` in all: 177 tests to 74).
The integration binary (`it`, two threads, `K9RS_PTY_NO_BUILD=1`) went from 94 s to about
42 s (39 to 50 s over repeated runs). Line coverage from the `k9rs-e2e` tests alone (the
`cov.sh` above with `cargo test -p k9rs-e2e`) is unchanged: 74.46 % before, 74.51 % after.

The flaky mixed-row edit and a `describe` timeout seen once in CI had the same kind of
cause: a wait satisfied by text that an earlier view already showed, or by a header drawn
before its rows. When a key needs a row, wait for the row or for the counted frame title
(`deployments(default)[1] /web`).

The harness now runs `cargo build -p k9rs` only when the binary is older than its sources,
so a warm `cargo test --workspace` no longer rebuilds it.

Known, not fixed here: log views opened by `:logs` save to the default directory and
ignore `screenDumpDir` (`controller/panels.rs` never calls `set_save_dir`).

### PTY coverage map

Feature to scenario; names are `module::test` under `crates/k9rs-e2e/tests/it/`.

| Feature | Scenario |
|---|---|
| Startup, YAML, containers, Esc and quit | `pty_basic::pods_open_as_yaml_and_containers_and_q_restores_the_terminal` |
| Command palette, tab completion, hiding completed pods | `pty_basic::the_palette_and_tab_completion_run_commands_and_keys` |
| History, `:history`, drill-down | `pty_basic::history_steps_back_and_forward_through_every_kind_of_view` |
| Namespaces: number keys, lists, marks, `-n` | `pty_basic::namespaces_are_picked_by_number_command_mark_and_flag` |
| Filters: saved, default, errors | `pty_basic::filters_are_saved_recalled_defaulted_and_checked` |
| UI settings, `views.yaml`, last view, live view, `noExitOnCtrlC` | `pty_views::ui_settings_the_last_view_and_a_view_sort_shape_the_screen` |
| Skins, context pins, `:ctx` | `pty_views::each_context_has_its_skin_and_pins_switch_on_alt_digits` |
| Column picker | `pty_views::the_column_picker_hides_a_column_for_the_kind` |
| Warning markers, events tab | `pty_views::warned_rows_are_marked_and_shift_e_follows_one_objects_events` |
| `--keymap`, `--crumbsless` | `pty_keys::the_emacs_preset_and_display_flags` |
| `keymap.yaml`, help | `pty_keys::a_remapped_key_triggers_its_action` |
| k9s keys, faults, help, table dumps | `pty_keys::the_k9s_keys` |
| Aliases, hot keys | `pty_keys::aliases_and_hot_keys_run_commands` |
| Plugins | `pty_keys::plugins_bind_their_keys_per_view` |
| Tabs | `pty_tabs::tabs_keep_their_own_view_stay_current_and_follow_the_context` |
| Split panes, mouse | `pty_tabs::split_panes_take_keys_where_the_focus_or_the_click_is` |
| Saved tabs | `pty_tabs::saved_tabs_open_again_and_changes_are_saved` |
| Describe | `pty_describe::describe_shows_the_object_and_what_relates_to_it` |
| Explain | `pty_describe::explain_browses_searches_and_reads_crd_schemas` |
| Custom jumps, config warnings for them | `pty_describe::enter_follows_custom_jumps_and_a_broken_one_is_warned_about` |
| Logs by label, regex, `-p` | `pty_logs::logs_of_pods_picked_by_label_name_or_previous_instance` |
| Container picker, workload logs | `pty_logs::logs_of_a_container_and_of_workloads` |
| JSON logs, levels, jaq, pipe | `pty_logs::json_logs_pretty_print_filter_by_level_and_jaq_and_pipe` |
| Muted sources, interactive pipe, saving logs, log settings | `pty_logs::muted_sources_interactive_pipes_saved_lines_and_log_settings` |
| Shell, attach, debug container, node shell off by default | `pty_exec::shell_attach_and_debug_a_pod_and_return_to_the_table` |
| `--legacy-exec` | `pty_exec::legacy_exec_runs_kubectl_with_the_same_target` |
| Node shell and node debug cleanup, SIGTERM | `pty_exec::node_shell_and_debug_pods_are_removed_even_on_sigterm` |
| ctrl-c with plugins and credential plugins | `pty_exec::ctrl_c_ends_plugins_not_k9rs` |
| File copy, `:cp` | `pty_workflows::files_are_copied_down_by_dialog_and_up_by_command` |
| Create, apply, edit, secret decode, terminal title | `pty_workflows::create_apply_edit_and_open_configmaps_and_secrets` |
| Custom resources: edit drafts, create, delete | `pty_workflows::a_custom_resource_table_edits_creates_and_deletes_and_keeps_drafts` |
| Set image, rollback, built-in descriptor columns | `pty_workflows::set_image_and_rollback_change_the_deployment` |
| Mixed kinds: bulk delete, typed confirmation | `pty_mixed::marked_rows_of_a_mixed_view_delete_by_their_own_kind` |
| Mixed kinds: `:workloads`, drill, edit, scale, plugins, shell | `pty_mixed::a_mixed_row_drills_edits_scales_and_runs_plugins_by_its_kind` |
| Keys with no row selected | `pty_mixed::a_key_that_needs_a_row_says_so_when_none_is_selected` |
| CPU and memory columns, delete | `pty_mixed::pod_and_node_rows_show_usage_and_deleted_rows_go` |
| Port forward from a pod, `:pf` | `pty_pf::a_pod_forward_is_marked_listed_survives_a_resize_and_stops` |
| Service and deployment forwards | `pty_pf::service_and_deployment_forwards_reach_a_ready_pod_behind_them` |
| Forward annotations, several ports | `pty_pf::port_annotations_and_the_dialog_choose_the_ports` |
| Restored forwards | `pty_pf::saved_forwards_are_restored_on_start_with_their_container` |
| Context proxy | `pty_config::the_context_proxy_carries_the_cluster_traffic` |
| Per-context config files | `pty_config::the_files_of_a_context_apply_to_it_alone` |
| Disabled pod counting | `pty_config::pod_counting_can_be_disabled` |
| Read-only: toggle, override, debug image | `pty_config::read_only_toggles_with_a_confirmation_and_an_allowed_override` |
| Read-only that cannot be lifted | `pty_config::read_only_from_the_flag_or_the_config_cannot_be_lifted` |
| Reactive config | `pty_config::a_reactive_config_is_read_again` |
| `:warnings` | `pty_config::broken_and_unsupported_settings_are_listed_in_warnings` |
| kubeconfig reload, context sync | `pty_config::context_sync_and_kubeconfig_changes_keep_the_view` |
| Prompting credential plugin | `pty_config::a_credential_plugin_that_prompts_gets_the_terminal` |
| `config import --update` | `pty_config::import_update_shows_changes_and_asks` |
| RBAC fallbacks, capacity, usage | `pty_rbac_views::cluster_wide_refusals_fall_back_to_namespaces_until_granted` |
| Refused actions, mixed views | `pty_rbac_views::refused_actions_are_greyed_out_and_mixed_views_skip_refused_kinds` |
| RBAC in helm, pulses, xray | `pty_rbac_views::helm_pulses_and_xray_say_what_they_may_not_list` |
| Live updates | `pty_live::created_changed_and_deleted_pods_show_without_refresh` |
| Large lists | `pty_live::a_large_list_shows_its_first_screen_and_then_every_row` |
| Pulses, capacity, sparklines | `pty_live::pulses_capacity_and_sparklines_show_live_numbers` |
| Helm releases, values, history, diff, manifest | `pty_helm_xray_diff::helm_releases_history_values_and_diff` |
| Helm in config maps, live diff | `pty_helm_xray_diff::helm_releases_in_configmaps_are_listed_and_followed_across_upgrades` |
| Xray tree | `pty_helm_xray_diff::xray_shows_owner_chains_custom_resources_included` |
| Xray actions | `pty_helm_xray_diff::xray_nodes_take_the_keys_of_table_rows` |
| Last-applied diff | `pty_helm_xray_diff::the_last_applied_diff_is_live_and_names_field_owners` |
| `:diff` across namespaces and contexts | `pty_helm_xray_diff::diffs_compare_objects_across_namespaces_and_contexts` |

## After the audit (2026-12-26, main 2df7058)

Same machine and commands as the baseline, measured by the orchestrator after the four
auditors' branches were merged (auditors: PTY/e2e, app+config+plugin, TUI+filter, libraries).
Read-only review agents were running beside the clean CI run, so its time is a little high.

| | Baseline | After consolidation | After the audit |
|---|---:|---:|---:|
| Test functions listed (`--list`) | 1095 | 1095 | 722 (−34 %) |
| of which PTY (k9rs-e2e) | 165 | 165 | 62 |
| Ignored | 4 | 4 | 6 |
| Test executables | 66 | 26 | 26 |
| `cargo xtask ci`, clean | 602 s | 519 s | 393 s |
| Warm `cargo test --workspace`, two runs | 267 / 222 s | 193 / 199 s | 113 / 61 s |
| Target dir after CI | 4.1 GiB | 3.2 GiB | 3.2 GiB |
| Line coverage (llvm-cov, all tests) | 90.77 % | 90.79 % | 90.43 % |

The VM's speed varies between sessions (see above), so compare times within a column
pair with care; the test count and coverage are exact.

Coverage per crate after the audit (llvm-cov, all tests): k9rs 90.88, k9rs-config 89.20,
k9rs-core 97.80, k9rs-fakeapi 84.00, k9rs-filter 98.41, k9rs-helm 95.53, k9rs-kube 92.59,
k9rs-mcp 93.44, k9rs-plugin 97.04, k9rs-resources 95.01, k9rs-testkit 93.75, k9rs-tui 93.47.
The largest drops are k9rs-tui (−0.50: unasserted colour mappings) and k9rs-filter (−0.65);
no crate lost more than 1 point. The auditors' own reports list what they kept on purpose
(safety rules, k9s compatibility, fixed bugs) and what they flagged.
