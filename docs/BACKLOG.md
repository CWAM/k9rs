# Backlog

Open items collected from the build agents' reports through wave 7, checked against the code on 2026-12-22 (reports `verify-a/b/c`).
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Bugs and unreachable features

- **Custom jumps:** kinds without a built-in descriptor are matched on object metadata only, and an API server field selector is not sent.
- **`ui.reactive`:** a changed kubeconfig list (`k9rs.kubeconfigs`) or metrics interval needs a restart; mixed-kind views and open detail and log views keep what they were opened with.
- **`apiServerTimeout`** is applied to each request's response headers, not to reading a large body.

## Performance (see `docs/performance.md`)

- **Partial first screen under a sort:** on the first load of a list over 4 000 rows sorted by a column other than name, every object is parsed once to pick the first 500 (not measured at 50k).
- **Memory:** about 12 KiB of RSS per pod at 50k, growing during use (not explained). Real pods carry `managedFields`, which are kept packed; compressing or dropping them has not been measured.
- **Filter latency:** the slowest keystroke at 50k pods is close to 100 ms on two cores; at 100k it is 100–300 ms.
- **Parsing:** metrics polls parse every object again (about 250 ms on two cores at 50k); mixed-kind views do so on the runtime thread for the kind polled.
- **Real cluster:** measure with `cargo xtask bench` (KWOK) and fill in the k9s column.

## Not yet built

- **Mixed-kind views:** no `EV` (warning) column; an `override: true` plugin of one kind takes its key from the rows of the others too.
- **XRay:** a custom resource that owns nothing is found only under a root of its own API group; nodes cannot be marked, port-forward and debug from a node are untested, and the tree footer lists its action keys even when read-only or RBAC refuses them.
- **Port-forward:** the port annotations are not read on services; the dialog forwards one port at a time (or all annotated ones); no resize test.
- **`:logs`:** no previous-instance form.
- **`jaq` in logs:** jaq cannot be interrupted inside one evaluation: the thread of a switched-off expression runs on until that line is done, holding a core and its memory.
- **Windows shell input** *(unverified: never built or run on Windows)*: keys are read as console events and turned into VT sequences.
- **File copy:** symlinks are skipped; no real-cluster test of `tar` variants (GNU, busybox).
- **Roadmap gaps not listed elsewhere:**
  - Phase 0: CI scale benchmark, syntect asset dump, wiremock testkit variant.
- **Phase 1 leftovers:**
  - limited-RBAC fallback for `:capacity`; refused pod metrics are reported but not retried namespace by namespace.
- **Phase 4 (ROADMAP):**
  - merged multi-cluster views;
  - GitOps status;
  - security report CRDs;
  - event retention;
  - JSON-RPC plugins;
  - optional AI assistant panel;
  - cluster discovery through `aws`/`az`/`gcloud`, update check (#657).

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
  - the musl builds, which need `rustup target add`, blocked in the sandbox (and the ring/aws-lc-sys C builds under musl are a risk);
  - Docker, Nix, makepkg, winget, `cargo binstall`;
  - the CI `packaging` job's `cargo-dist@0.34.0` install.
- **No `cliff.toml` yet:** changelog generation uses git-cliff defaults.
- **Doc and packaging fixes:** PUBLISHING.md section 7 mentions a `cargoHash` the flake does not have (it uses `cargoLock.lockFile`); RELEASING.md tries `cargo binstall` before the crates.io publish; the AUR PKGBUILD installs no licence file; no `.dockerignore` (`COPY . .` sends `target/`); Dockerfile and flake comments about aws-lc-sys are stale (it is not in Cargo.lock).
- **Test-suite audit before the first release** (requested 2026-12-24): the suite has grown to about 1,040 test functions, 49 integration-test files (26 of them PTY/e2e) and 67 insta snapshots, and every wave added more. Run aggressive auditor agents, separate from the ones that wrote the tests, to review every test and keep it only if it earns its place:
  - delete tests that duplicate another test's coverage, test a library's behaviour rather than ours, pin incidental details (exact wording, layout) without guarding a real regression, or only exercise code paths that no longer exist;
  - merge near-identical tests into table-driven ones, and overlapping PTY tests into fewer end-to-end scenarios (PTY tests are the slowest and flakiest);
  - flag tests that pass for the wrong reason (an earlier wave found a PF-marker test matching text in the header) and tests that are timing-dependent;
  - keep a test that guards a fixed bug, a safety rule (read-only mode, secret redaction, MCP write gates, typed confirmations), or a k9s-compatibility behaviour, even if coverage overlaps;
  - measure before and after: test count, `cargo xtask ci` wall time, target-dir size, and line coverage (`cargo llvm-cov`), so the cut does not silently drop coverage of real behaviour. Coverage is a check, not the goal.
- **README:** says 29 built-in kinds (46), links `#status-as-of-2026-12-21`, and overstates the k9s settings used.

## Test and infrastructure

- **Never run against a real cluster:** the kind e2e (`cargo xtask e2e`), the KWOK bench (`cargo xtask bench`), and the macOS and Windows CI matrix. The first real runs are the maintainer's. The vendored metrics-server manifest (v0.7.2) was written from memory; verify it.
- **fakeapi:** the only controller recreates deleted ReplicaSet pods (`--controllers`); no Deployment rollouts, Jobs or garbage collection beyond delete cascades.
- **`scale.rs` regression guard** (`k9rs-e2e/tests/scale.rs:60`) is not run by CI or xtask.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
