# Backlog

Open items collected from the build agents' reports through the wave 13 audit. Checked line by line against the code on 2026-12-22
(reports `verify-a/b/c`); later entries were added as found.
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Performance (see `docs/performance.md`)

- **Partial first screen under a sort:** on the first load of a list over 4 000 rows sorted by a column other than name, every object is parsed once to pick the first 500 (not measured at 50k).
- **Memory:** about 9 KiB of RSS per pod at 50k. Real pods carry `managedFields`, which are kept packed; compressing or dropping them has not been measured.
- **Server tables:** kinds without a descriptor and without a readable `CustomResourceDefinition` (built-ins, aggregated APIs) are still listed again in full on changes; so is `k9rs-mcp`'s listing of any such kind.
- **Filter latency:** at 100k pods a keystroke takes 120–200 ms on two idle cores (50k: at most about 65 ms).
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

- **Awaits still inline in the controller loop:** the access reviews made when a table is opened (cached afterwards), and rebuilding the client after a kubeconfig change or an authentication failure (which may run a credential plugin). A slow API server delays other messages for as long as those take.
- **Columns before their table (COR-10):** the controller now spawns the feed after sending the push. The old order could not be made to lose rows in a test without widening the window, so the test guards the order rather than reproducing a failure.
- **`:cp` and `~` on Windows** *(unverified)*: `cp.rs` reads only `HOME`, the other two home lookups differ (ARC-8).

## Safety (left over from the final audit)

- **Node pods after a crash:** a panic or SIGKILL leaves a node shell or debug pod until its deadline (4 h) or the next node shell. Where there is no machine id (macOS, Windows) the sweep still tells machines apart by host name alone.
- **ctrl-c sweep without `/proc`** (macOS, BSD): every child left in the process group of k9rs is interrupted along with a stuck foreground child (background plugins and the jaq worker have groups of their own, so they are spared).
- **Shell plugins:** the warning covers POSIX shells, `fish` and `csh` given `-c`, PowerShell and `cmd /c` (also nested, as in `kubectl exec … -- sh -c`), not scripts run by `ssh`, `watch` or another interpreter; `$INPUT_*` is pasted unquoted with only a flash warning.

## Left from the security and code review of 2026-12-27

Fixed from that review: S1 and Q1 (one interpreter classifier), S2 and Q4 (control, bidi and
zero-width characters shown as `<U+XXXX>` in saved, piped, copied and MCP text), S3 (deletes,
kills and evictions bound to the object's UID), S4 (MCP writes confirmed by the user through
elicitation where the client can ask), S5 (read-only CI token, actions pinned to commits),
Q3, Q5, T2. Open:

- **Q2, large modules:** `controller.rs`, `log_view.rs`, `root.rs`, `actions.rs`,
  `table_view.rs` (1,700 to 2,400 lines). Split one at a time, moving code without editing it,
  when next working in one of them; no behaviour depends on it.
- **T1 on newer clippy:** the three `list_*` handlers in `k9rs-mcp/src/server.rs` are async
  trait methods that await nothing (`unused_async_trait_impl`); return `std::future::ready(..)`
  when CI's toolchain moves past 1.97. Run the new clippy then; the rest was fixed by pattern.
- **Not escaped yet:** table save (`ctrl-s`) writes cell text unfiltered; MCP audit lines on
  stderr and API error messages in failed writes carry server text as is.
- **Shell plugins, gaps:** a `cmd` switch glued to its script (`/cecho …`) and fish's `-C` /
  `--init-command` are not recognised.
- **Module-level `#![allow]`s** (24) are still `allow`, not `expect`.

## Release readiness

- **Check the Sublime Packages notice word for word** in `xtask/src/licenses.rs` against <https://github.com/sublimehq/Packages/blob/master/LICENSE> (corrected on 2026-12-26 from two secondary sources; the file itself could not be fetched verbatim), then run `cargo xtask licenses`.
- **Repository home:** `github.com/cwam/k9rs` (decided 2026-12-26; every URL uses it).
  Create the repository and push before publishing anything, and claim the crates.io,
  winget (`cwam.k9rs`) and AUR (`k9rs-bin`) names ([PUBLISHING.md](PUBLISHING.md) section 0).
- **Unfilled placeholders:**
  - the Homebrew tap repo `cwam/homebrew-tap` and the `HOMEBREW_TAP_TOKEN` secret;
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
- **Test-suite audit:** done; see [test-audit.md](test-audit.md).

## Test and infrastructure

- **Never run against a real cluster:** the kind e2e (`cargo xtask e2e`), the KWOK bench (`cargo xtask bench`), and the macOS and Windows CI matrix. The first real runs are the maintainer's.
- **fakeapi:** the only controller recreates deleted ReplicaSet pods (`--controllers`); no Deployment rollouts, Jobs or garbage collection beyond delete cascades.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
