# Backlog

Open items collected from the build agents' reports through the wave 13 audit. Checked line by line against the code on 2026-12-22
(reports `verify-a/b/c`); later entries were added as found.
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Performance (see `docs/performance.md`)

- **Partial first screen under a sort:** on the first load of a list over 4 000 rows sorted by a column other than name, every object is parsed once to pick the first 500 (not measured at 50k).
- **Memory:** about 9 KiB of RSS per pod at 50k. Real pods carry `managedFields`, which are kept packed; compressing or dropping them has not been measured. The [performance.md](performance.md) tables older than the switch to mimalloc (and its 100k figures) have not been re-measured.
- **Server tables:** kinds without a descriptor and without a readable `CustomResourceDefinition` (built-ins, aggregated APIs) are still listed again in full on changes; so is `k9rs-mcp`'s listing of any such kind.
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

## k9s keys not built

See [Differences from k9s](KEYBINDINGS.md#differences-from-k9s).

- `z` on pods (sanitize): a bulk delete that needs a typed confirmation.
- `u` (used by), `n` (copy namespace), `w` (warp to namespace), context rename.
- Log views: mark (`m`), all containers (`a`), `ctrl-s` to save, column lock.
- `shift-j` with several owners goes to the controlling one without asking.

## App correctness (left from the final audit)

- **Awaits still inline in the controller loop:** the access reviews made when a table is opened (cached afterwards), and rebuilding the client after a kubeconfig change or an authentication failure (which may run a credential plugin). A slow API server delays other messages for as long as those take.
- **Columns before their table (COR-10):** the controller now spawns the feed after sending the push. The old order could not be made to lose rows in a test without widening the window, so the test guards the order rather than reproducing a failure.
- **`:cp` and `~` on Windows** *(unverified)*: `cp.rs` reads only `HOME`, the other two home lookups differ (ARC-8).

- **A second `e` edit of an object** *(unverified, needs a real API server)*: each edit server-side applies only what changed, as field manager `k9rs`. Server-side apply removes fields a manager applied before and no longer sends, unless another manager owns them, so a later edit of another field may drop or reset what an earlier one set. The fake API does not model field ownership.

## Safety (left over from the final audit)

- **Node pods after a crash:** a panic or SIGKILL leaves a node shell or debug pod until its deadline (4 h) or the next node shell. Where there is no machine id (macOS, Windows) the sweep still tells machines apart by host name alone.
- **ctrl-c sweep without `/proc`** (macOS, BSD): every child left in the process group of k9rs is interrupted along with a stuck foreground child (background plugins and the jaq worker have groups of their own, so they are spared).
- **Shell plugins:** the warning covers shells given `-c` (also nested, as in `kubectl exec … -- sh -c`), not scripts run by `ssh`, `watch` or another interpreter; `$INPUT_*` is pasted unquoted with only a flash warning.

## Release readiness

- **Check the Sublime Packages notice word for word** in `xtask/src/licenses.rs` against <https://github.com/sublimehq/Packages/blob/master/LICENSE> (corrected on 2026-12-26 from two secondary sources; the file itself could not be fetched verbatim), then run `cargo xtask licenses`.
- **Repository home:** every URL says `github.com/k9rs/k9rs`, an owner that has
  **not been claimed**. Claim it (or pick another and replace it) before the
  repository, the README's install commands or any package is published
  ([PUBLISHING.md](PUBLISHING.md) section 0). The same holds for the crates.io,
  winget and AUR names.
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
- **Test-suite audit:** done; see [test-audit.md](test-audit.md).

## Test and infrastructure

- **Never run against a real cluster:** the kind e2e (`cargo xtask e2e`), the KWOK bench (`cargo xtask bench`), and the macOS and Windows CI matrix. The first real runs are the maintainer's. The vendored metrics-server manifest (v0.7.2) was written from memory; verify it.
- **fakeapi:** the only controller recreates deleted ReplicaSet pods (`--controllers`); no Deployment rollouts, Jobs or garbage collection beyond delete cascades.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
