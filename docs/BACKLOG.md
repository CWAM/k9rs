# Backlog

Open items collected from the build agents' reports through the wave 13 audit. Checked line by line against the code on 2026-12-22
(reports `verify-a/b/c`); later entries were added as found.
Items fixed since then are removed. Anything marked *(unverified)* was reported earlier and
may have been fixed in passing; check before working on it.

## Performance (see `docs/performance.md`)

- **Partial first screen under a sort:** picking the first 500 rows of a list sorted by a column other than name parses every object: about 0.2 s at 50k and 0.4 s at 100k.
- **Memory:** about 9 KiB of RSS per pod at 50k. Real pods carry `managedFields`, which are kept packed; compressing or dropping them has not been measured.
- **Server tables:** kinds without a descriptor and without a readable `CustomResourceDefinition` (built-ins, aggregated APIs) are still listed again in full on changes; so is `k9rs-mcp`'s listing of any such kind.
- **Filter latency:** at 100k pods a keystroke that looks at every row (first letters, `Backspace`, fuzzy, regex) still takes about 110 ms or more. Keeping each row's text in one buffer is the likely next step; it costs memory and must follow ages.
- **Recompute on metrics polls:** at 100k pods each poll sorts and filters every row again (about 0.2 s of both cores every 10 s), also when neither depends on usage.
- **Real cluster:** the k9s column is filled from KWOK on one macOS laptop (`cargo xtask bench --compare`, [benchmark.md](benchmark.md)). Still open: a cluster with logs and metrics, Linux, scrolling FPS, and time from watch sync for k9s.
- **Start-up against sofka:** sofka 0.44.1 shows the pods view 10–27 % sooner than k9rs on KWOK (1,500 to 50,000 pods) and opens `:statefulsets` about 15 ms sooner at 1,500 and 10,000 pods, within the spread of ten runs ([benchmark.md](benchmark.md)). Not yet profiled.

## Not yet built

- **Windows shell input** *(unverified: never built or run on Windows)*: keys are read as console events and turned into VT sequences.
- **File copy:** no real-cluster test of `tar` variants (GNU, busybox).
- **Phase 4 (ROADMAP):**
  - merged multi-cluster views;
  - GitOps status: ownership, drift, Argo CD resource trees and per-resource sync, HelmRelease reset, MCP tools (the Flux and Argo CD tables and actions are built, [ADR-0012](adr/0012-gitops-actions.md));
  - security report CRDs;
  - event retention;
  - JSON-RPC plugins;
  - optional AI assistant panel;
  - cluster discovery through `aws`/`az`/`gcloud`, update check (#657).

- **Why (`shift-y`) for more kinds:** Ingress (backends, TLS secret expiry), Gateway API `HTTPRoute` (parent and backend refs), HPA (targets, `ScalingActive`), PDB (disruptions allowed), cert-manager `Certificate` and External Secrets `ExternalSecret` get only the generic conditions check today. Pods' own events are not read for the pods listed under a workload.
- **Timeline (`shift-t`):** mixed-kind views (`:pods,svc`) and custom resources listed through server tables do not feed it; nor does a kind no view watches. In a mixed-kind view `:why` and `:timeline` are refused (the keys work there).

## Headless modes (ADR-0015)

- `--snapshot` has no wide output, ignores the saved column layout, prints one kind, and fails where the TUI would narrow to permitted namespaces.
- There is no watch or streaming output, and no logs, describe or YAML snapshot.

## App correctness (left from the final audit)

- **Columns before their table (COR-10):** the controller now spawns the feed after sending the push. The old order could not be made to lose rows in a test without widening the window, so the test guards the order rather than reproducing a failure.

## Safety (left over from the final audit)

- **Node pods after a crash:** a panic or SIGKILL leaves a node shell or debug pod until its deadline (4 h) or the next node shell. Where there is no machine id (macOS, Windows) the sweep still tells machines apart by host name alone.
- **ctrl-c sweep without `/proc`** (macOS, BSD): every child left in the process group of k9rs is interrupted along with a stuck foreground child (background plugins and the jaq worker have groups of their own, so they are spared).
- **Shell plugins:** the warning covers POSIX shells, `fish` and `csh` given `-c` (`fish` also `-C` / `--init-command`), PowerShell and `cmd /c` (also nested, as in `kubectl exec … -- sh -c`), not scripts run by `ssh`, `watch` or another interpreter; `$INPUT_*` is pasted unquoted with only a flash warning.

## Left from the security and code review of 2026-12-27

Fixed from that review: S1 and Q1 (one interpreter classifier), S2 and Q4 (control, bidi and
zero-width characters shown as `<U+XXXX>` in saved, piped, copied and MCP text), S3 (deletes,
kills and evictions bound to the object's UID), S4 (MCP writes confirmed by the user through
elicitation where the client can ask), S5 (read-only CI token, actions pinned to commits),
Q2 (`root.rs`, `controller.rs`, `actions.rs`, `log_view.rs` and `table_view.rs` split by concern
on 2026-12-29, moving code without editing it), Q3, Q5, T1 (by pattern; unconfirmed on a newer
clippy), T2, the remaining escaping (table save, MCP audit lines) and the two shell-plugin gaps.
Open:

- **Module-level `#![allow]`** (1) is still `allow`: `k9rs-resources/src/describe/mod.rs`, where `wildcard_imports` fires in the lib build but not in the lib test build.

## Release readiness

- **Repository home:** `github.com/cwam/k9rs` (decided 2026-12-26; every URL uses it).
  Claim the crates.io,
  winget (`cwam.k9rs`) and AUR (`k9rs-bin`) names ([PUBLISHING.md](PUBLISHING.md) section 0).
- **Unfilled placeholders:**
  - the Nix `fakeHash`;
  - AUR `SKIP` sums;
  - winget `InstallerSha256`;
  - package repositories: the signing keys, the `packages` environment and its
    secrets, the host and its upload step, `https://packages.example.invalid/k9rs`,
    the deb `maintainer` address and `PKG_REPOS_ENABLED`
    ([PUBLISHING.md](PUBLISHING.md) section 10). A follow-up: Sigstore/SLSA
    attestations for releases and packages.
  The one-off setup for each is in [PUBLISHING.md](PUBLISHING.md).
- **crates.io:** ready. `cargo publish --workspace --dry-run` passes (test crates are path-only dev-dependencies, `k9rs-testkit` has `publish = false`).
- **`k9rs-mcp` ships in the release** with its own archives and Homebrew formula (decided 2026-12-23).
- **Trusted Publishing for crates.io** (no stored token): needs a publish job in CI after the first manual publish.
- **Unverified:**
  - Docker, Nix, makepkg, winget, `cargo binstall`.
  The release workflow itself is verified: `v0.1.0-rc.1` (2026-12-28) built and
  published every archive, musl included, the installers and both formulae.
- **Test-suite audit:** done; see [test-audit.md](test-audit.md).

## Test and infrastructure

- **Not run yet:** the tests on Windows (that CI job failed at clippy on 2026-12-30), and the KWOK scale bench (`cargo xtask bench`) beyond one run at 2,000 pods to check the harness. The kind e2e (`cargo xtask e2e`) and the Linux and macOS tests pass in CI. On KWOK (macOS), `cargo xtask bench --compare` has run k9s, k9rs and sofka up to 50,000 pods ([benchmark.md](benchmark.md)).
- **TLS workarounds ([ADR-0016](adr/0016-tls-workarounds.md)):** tested against a local TLS 1.3 server only, not against AKS, MicroK8s or `tsh proxy kube`. `k9rs-kube/src/tls/builder.rs` copies kube-client 5.3's client stack: compare it with kube's `make_generic_builder` at every kube upgrade. With an exec plugin's certificate the client's `valid_until` is the certificate's `notAfter`, not the plugin's `expirationTimestamp` (kube does not expose it).
- **fakeapi:** the only controller recreates deleted ReplicaSet pods (`--controllers`); no Deployment rollouts, Jobs or garbage collection beyond delete cascades.
- **PTY tests** are timing-sensitive on loaded machines; prefer filters and `expect` over cursor-position assumptions.
- **Parallel development:** use a private `CARGO_TARGET_DIR` per worktree (see CONTRIBUTING).
