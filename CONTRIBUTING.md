# Contributing to k9rs

Thanks for helping. Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) first; the
decisions are in [docs/adr/](docs/adr/).

## Licensing

k9rs is dual-licensed **Unlicense OR MIT** ([ADR-0009](docs/adr/0009-license.md)).
Contributions are accepted under the same terms (inbound = outbound): by opening
a pull request you agree your work may be used under either licence. Do not copy
code from GPL/AGPL projects. k9s and kubectl are Apache-2.0: prefer to read them
for behaviour and write your own code. If you do copy or translate code or data
from them (or any other project), it keeps its licence: say so in a header at
the item (project, path, version, licence) and add it to [NOTICE](NOTICE).

## Getting set up

* Rust stable. MSRV is **1.95** (set in `Cargo.toml`; there is deliberately no
  `rust-toolchain.toml`, so your installed stable is used). CI pins its
  toolchain (currently **1.97**, in `.github/workflows/ci.yml`) so that a new
  Rust release cannot turn CI red with lints nobody has seen; bump it on purpose,
  in its own commit, and fix what the new clippy reports. Actions from outside
  GitHub are pinned to commits: for the toolchain, use the head of
  `dtolnay/rust-toolchain`'s branch of that name
  (`git ls-remote https://github.com/dtolnay/rust-toolchain refs/heads/1.98`).
* Optional: `cargo-nextest`, `cargo-insta`, `cargo-deny`, `cargo-machete`, Node (for `jscpd`).

### Parallel work in several worktrees

Give each worktree its **own** target directory. A shared one lets artefacts
from one branch be picked up by another.

```sh
export CARGO_TARGET_DIR="$HOME/target-k9rs-$(basename "$PWD")"
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0  # saves disk
```

## Testing locally

You never need GitHub Actions to know whether a change works. There are four tiers:

| Tier | Command | Needs | Time |
|------|---------|-------|------|
| 1. Unit + lint | `cargo xtask ci` | Rust only (offline) | ~1 min |
| 2. Fake API server + PTY tests | `cargo test -p k9rs-fakeapi -p k9rs-e2e` | Rust only (no Docker) | ~1 min after build |
| 3. End-to-end | `cargo xtask e2e` | `kind`, `kubectl`, a container runtime | a few min |
| 4. Scale bench | `cargo xtask bench` | `kwokctl`, `kubectl`, a container runtime | several min |
| 4b. k9s/k9rs/sofka comparison | `cargo xtask bench --compare` | the same, plus `k9s` and a sofka build | 10 min at 1,500 pods |

CI additionally runs on Linux, macOS and Windows: `cargo doc`, an MSRV (1.95) build,
`cargo deny check`, `cargo machete` and the duplication gate below. The CI `e2e` job runs
exactly `cargo xtask e2e --with-metrics`, and the `scale` job runs
`cargo xtask bench --fake --guard` (20k pods against generous budgets). `cargo xtask ci`
leaves the guard out because it needs a release build; run it yourself after changing
watches, tables, filtering or sorting.

Each crate links its integration tests into one binary, `tests/it/main.rs` (a crate with a
single test file keeps it directly in `tests/`). Add a new file as a module there, not as a
new file in `tests/`; select tests by path, e.g. `cargo test -p k9rs-kube --test it ops::`.

### Tier 1: `cargo xtask ci`

`cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace`. Fully offline: the
e2e tests in `crates/k9rs-e2e` print `SKIP` and return unless `K9RS_E2E_KUBECONFIG` is set.

### Tier 2: fake API server and PTY tests (no Docker needed)

`crates/k9rs-fakeapi` is an in-memory Kubernetes API server (discovery, list/watch, create,
patch, delete, scale, logs, metrics, access reviews, exec, attach and port-forward) seeded from
`crates/k9rs-fakeapi/fixtures/*.yaml`. The `crates/k9rs-e2e/tests/it/pty_*.rs` tests run the
real `k9rs` binary against it in a pseudo-terminal, send keys and check the screen text.
They are part of `cargo test --workspace` (and so of tier 1), run on Unix only, and dump the
screen on failure.

```sh
cargo test -p k9rs-fakeapi                                   # the server itself
cargo test -p k9rs-e2e pty_                                 # the UI
cargo test -p k9rs-e2e pty_basic::                           # one module of it
```

The tests run `cargo build -p k9rs` themselves. Set `K9RS_BIN=/path/to/k9rs` to test a
specific binary instead.

To try the UI by hand:

```sh
cargo xtask demo                        # fixtures only
cargo xtask demo --churn --pods 5000    # changing cluster, many pods (add `-- -A` for all namespaces)
```

Config, state and cache go to `target/demo/xdg/`; your own configuration and kubeconfig are
not touched. To run the server on its own (for `kubectl get`, say):

```sh
cargo run -p k9rs-fakeapi -- --write-kubeconfig /tmp/fake-kubeconfig --churn
```

The fake is not a cluster: it speaks plain HTTP, runs no controllers (with `--controllers` a
deleted pod of a ReplicaSet is recreated, nothing else), answers exec, attach and port-forward with a stand-in, and treats strategic-merge patches as merge
patches. Use tier 3 for anything that depends on real API server behaviour.

### Tier 3: `cargo xtask e2e`

Creates a throwaway [kind](https://kind.sigs.k8s.io) cluster from `tests/e2e/kind.yaml`,
applies `tests/e2e/fixtures/*.yaml` (namespace `k9rs-e2e`: a 2-replica Deployment, a
CrashLoopBackOff pod, a completed Job, a suspended CronJob, ConfigMap/Secret/Service, a CRD
`widgets.e2e.k9rs.dev` with one CR, and a ServiceAccount restricted to the namespace), runs
`cargo test -p k9rs-e2e`, then deletes the cluster (also on failure or Ctrl-C).
Your `~/.kube/config` is never read or modified: the kubeconfig lives in
`target/e2e/kubeconfig` and is only passed to child processes.

macOS setup:

```sh
brew install kind kubectl
# plus ONE container runtime:
#   Docker Desktop (or: brew install --cask docker)
#   OrbStack       brew install orbstack && orb start
#   colima         brew install colima docker && colima start
#   podman         brew install podman && podman machine init && podman machine start
```

```sh
cargo xtask e2e                         # create, test, delete
cargo xtask e2e --keep                  # leave the cluster running for poking around
cargo xtask e2e --reuse --keep          # fast inner loop: reuse (or create and keep) the cluster
cargo xtask e2e --image kindest/node:v1.34.0
cargo xtask e2e --runtime podman
cargo xtask e2e --with-metrics          # also install the vendored metrics-server
cargo xtask e2e -- rbac -- --nocapture  # extra args go to `cargo test -p k9rs-e2e`
```

With `--keep`, use the cluster yourself:
`KUBECONFIG=target/e2e/kubeconfig kubectl get pods -A` (or run k9rs against it).

### Tier 4: `cargo xtask bench`

Uses [KWOK](https://kwok.sigs.k8s.io) (`brew install kwok`) to create a cluster with fake
nodes and 50 000 fake pods, subscribes to all pods through `k9rs-kube`, and appends time to
first snapshot and RSS to `bench/results.jsonl` in the target directory (`target/`, or
`$CARGO_TARGET_DIR`). Options: `--nodes`, `--pods`, `--batch`, `--runtime`, `--keep`. Pod
creation is batched through `kubectl` and takes a while. The kubeconfig lives in the
target directory and is passed to every `kwokctl` and `kubectl` call; `~/.kube/config` is
not touched. The cluster is deleted afterwards, also on failure and Ctrl-C.

`cargo xtask bench --compare` runs k9s, k9rs and sofka on such a cluster (1,500 pods by
default) and compares start-up, memory, filtering and `:statefulsets`; see
[docs/benchmark.md](docs/benchmark.md) for the method, the options and the results.
`compare::fake_smoke` (part of tier 1 on Unix) runs its driver against the fake API
server, with k9s too when it is on `PATH`.

Without a cluster, `cargo xtask bench --fake` drives the release binary against the fake
API server; see [docs/performance.md](docs/performance.md).

### Troubleshooting

* **"container runtime is not running"**: start Docker Desktop, `orb start` or `colima start`.
* **podman**: pass `--runtime podman`; xtask then sets `KIND_EXPERIMENTAL_PROVIDER=podman`
  for kind. On macOS run `podman machine start` first. Rootless podman needs cgroup v2.
* **Apple Silicon**: `kindest/node` and `registry.k8s.io/pause` are multi-arch, nothing to do.
  Make sure your runtime has enough memory (4 GiB is comfortable).
* **"cluster already exists"** (e.g. after a crash): `kind delete cluster --name k9rs-e2e`,
  or pass `--reuse`.
* **Leftover state**: `rm -rf target/e2e target/bench`.
* **Image pulls fail**: fixtures use `registry.k8s.io` images to avoid Docker Hub rate limits;
  check that the runtime has network access.

## How to add a resource kind

The target is **one descriptor entry and no new view code** (ADR-0002).

1. Add an entry to `crates/k9rs-resources/descriptors/builtin.yaml`: the GVR,
   whether it is namespaced, its columns and capabilities.
2. If a column needs a computed value (like pod status), add **one** function in
   `crates/k9rs-resources/src/funcs/` and reference it from the entry. Do not
   compute it in the UI.
3. Add a test that renders a sample JSON object into a `Row`.
4. Kinds with no descriptor still work through the generic fallback (server-side
   `Table` columns), so only add one when you need custom columns, health or actions.

## Duplication gate and the ratchet

`jscpd` scans `crates/` (tests and snapshots excluded, see `.jscpd.json`) with
`--min-tokens 70`. CI fails if duplicated code exceeds `JSCPD_THRESHOLD`
(in `.github/workflows/ci.yml`, currently **0.05 %**; the measured baseline is 0 %, see
[docs/redundancy-report.md](docs/redundancy-report.md)).

It is a ratchet: when the real number drops, lower the threshold in the same PR;
**never raise it**. If you hit a false positive (descriptors and generated code
are the usual suspects), prefer restructuring; otherwise discuss exclusions in the PR.
Run it locally with `npx jscpd@4 crates --config .jscpd.json`.

## Pull request checklist

(also in the PR template, from [ADR-0008](docs/adr/0008-redundancy-gates.md))

- [ ] `cargo xtask ci` passes.
- [ ] Does this duplicate an existing helper? Check the "one owner per concept" table in ARCHITECTURE.md.
- [ ] Could it be a descriptor or config entry instead of code?
- [ ] New behaviour has a test; screens have an `insta` snapshot.
- [ ] No new dependency without a reason (machete and deny must stay green).
- [ ] Docs or an ADR are updated if a decision changed.

## Commit style

Conventional commits (`feat(tui): …`, `fix(kube): …`, `docs: …`), small and logical.

## Dependencies

After adding, removing or updating one, run `cargo xtask licenses` and commit
`THIRD-PARTY-LICENSES.md`; CI checks that it is current.
