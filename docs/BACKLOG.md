# Backlog

Open items collected from the build agents' reports through wave 7, checked against the code on 2026-12-22 (reports `verify-a/b/c`).
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Performance (see `docs/performance.md`)

- **Partial first screen under a sort:** on the first load of a list over 4 000 rows sorted by a column other than name, every object is parsed once to pick the first 500 (not measured at 50k).
- **Memory:** about 12 KiB of RSS per pod at 50k, growing during use (not explained). Real pods carry `managedFields`, which are kept packed; compressing or dropping them has not been measured.
- **Filter latency:** the slowest keystroke at 50k pods is close to 100 ms on two cores; at 100k it is 100–300 ms.
- **Real cluster:** measure with `cargo xtask bench` (KWOK) and fill in the k9s column.

## Not yet built

- **Windows shell input** *(unverified: never built or run on Windows)*: keys are read as console events and turned into VT sequences.
- **File copy:** no real-cluster test of `tar` variants (GNU, busybox).
- **Phase 4 (ROADMAP):**
  - merged multi-cluster views;
  - GitOps status;
  - security report CRDs;
  - event retention;
  - JSON-RPC plugins;
  - optional AI assistant panel;
  - cluster discovery through `aws`/`az`/`gcloud`, update check (#657).

## App correctness (left from the final audit)

- **Awaits still inline in the controller loop:** `:ctx` (connect and discovery) and the refresh of discovery and permissions. A slow API server delays other messages for as long as those take.
- **A quiet watch after an error** counts as live again after 20 s of silence (`ReflectorConfig::recovery_quiet`). A server that takes longer than that to fail a request would show "live" between attempts.
- **Node-shell pods** are not deleted when a panic ends the process; their deadline removes them.
- **Columns before their table (COR-10):** the controller now spawns the feed after sending the push. The old order could not be made to lose rows in a test without widening the window, so the test guards the order rather than reproducing a failure.
- **`:cp` and `~` on Windows** *(unverified)*: `cp.rs` reads only `HOME`, the other two home lookups differ (ARC-8).

## Release readiness

- **Repository home:** every URL says `github.com/k9rs/k9rs`; pick the real owner first ([PUBLISHING.md](PUBLISHING.md) section 0).
- **Unfilled placeholders:**
  - the Homebrew tap repo `k9rs/homebrew-tap` and the `HOMEBREW_TAP_TOKEN` secret;
  - the Nix `fakeHash`;
  - AUR `SKIP` sums;
  - winget `InstallerSha256`.
  The one-off setup for each is in [PUBLISHING.md](PUBLISHING.md).
- **crates.io:** ready. `cargo publish --workspace --dry-run` passes (test crates are path-only dev-dependencies, `k9rs-testkit` has `publish = false`).
- **`k9rs-mcp` ships in the release** with its own archives and Homebrew formula (decided 2026-12-23).
- **Trusted Publishing for crates.io** (no stored token): needs a publish job in CI after the first manual publish.
- **Unverified:**
  - the musl builds, which need `rustup target add`, blocked in the sandbox (and the C build of `ring` under musl is a risk);
  - Docker, Nix, makepkg, winget, `cargo binstall`;
  - the CI `packaging` job's `cargo-dist@0.34.0` install.
- **Test-suite audit before the first release** (requested 2026-12-24): the suite has grown to about 1,040 test functions, 49 integration-test files (26 of them PTY/e2e) and 67 insta snapshots, and every wave added more. Run aggressive auditor agents, separate from the ones that wrote the tests, to review every test and keep it only if it earns its place:
  - delete tests that duplicate another test's coverage, test a library's behaviour rather than ours, pin incidental details (exact wording, layout) without guarding a real regression, or only exercise code paths that no longer exist;
  - merge near-identical tests into table-driven ones, and overlapping PTY tests into fewer end-to-end scenarios (PTY tests are the slowest and flakiest);
  - flag tests that pass for the wrong reason (an earlier wave found a PF-marker test matching text in the header) and tests that are timing-dependent;
  - keep a test that guards a fixed bug, a safety rule (read-only mode, secret redaction, MCP write gates, typed confirmations), or a k9s-compatibility behaviour, even if coverage overlaps;
  - measure before and after: test count, `cargo xtask ci` wall time, target-dir size, and line coverage (`cargo llvm-cov`), so the cut does not silently drop coverage of real behaviour. Coverage is a check, not the goal.

## Test and infrastructure

- **Never run against a real cluster:** the kind e2e (`cargo xtask e2e`), the KWOK bench (`cargo xtask bench`), and the macOS and Windows CI matrix. The first real runs are the maintainer's. The vendored metrics-server manifest (v0.7.2) was written from memory; verify it.
- **fakeapi:** the only controller recreates deleted ReplicaSet pods (`--controllers`); no Deployment rollouts, Jobs or garbage collection beyond delete cascades.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
