# Benchmark: k9s, k9rs and sofka

Method: sofka's k9s benchmark (`scripts/benchmark-k9s.py` and `docs/benchmark-k9s.md` of
[sofka](https://github.com/nklmilojevic/sofka) at `91ad233`, MIT OR Apache-2.0, Copyright (c)
2026 Nikola Milojević), reimplemented in Rust and extended to three programs.

RESULTS_PLACEHOLDER

## What is measured

Each program starts in a fresh pseudo-terminal of 180 × 50, read-only, across all
namespaces, on the pods view, with an explicit kubeconfig and context:

| Program | Command line |
|---|---|
| k9s | `k9s --kubeconfig KC --context CTX --readonly -A -c pods --splashless --logoless` |
| k9rs | `k9rs --kubeconfig KC --context CTX --readonly -A -c pods --no-import` |
| sofka | `sofka --kubeconfig KC --context CTX --readonly -A pods` |

The harness checks each flag against the program's `--help` first, and adds
`--splashless` and `--logoless` only where k9s lists them. Then, in one process:

1. **Pods view ready:** from starting the process until the title counts at least 95 %
   of the pods that existed when the benchmark started and at least 20 lines show a pod
   status (`Running`, `Succeeded`, `Completed` or `Pending`). The titles read
   `pods(all)[1510]` (k9s), `pods[1510]` (k9rs) and `pods [1,510]` (sofka).
2. **RSS:** 5 s after ready, five samples 0.25 s apart; a run reports their median, and
   the table the median of the runs.
3. **CPU:** CPU time (user + system) the process used until ready, and its use over the
   next ~6 s (the RSS wait) as a percentage of one core.
4. **Filter for one pod:** `/`, the name of a running pod that is not part of another pod's
   name, `Enter`; timed from `/` until the title counts 1 and the pod's row shows
   `Running`. A live filter may finish before `Enter`, so typing is included.
5. **Clear the filter:** `Esc`, until the title counts the pods again.
6. **`:statefulsets`:** `:`, `statefulsets`, `Enter`, until the title counts all
   StatefulSets (5). It includes the API request of a kind not yet watched.
7. **Version and help:** `--version` (`k9s version --short`) and `--help`, 100 runs each
   after one warm-up, in rotating order, output to `/dev/null`. No cluster is involved.

The screen is read every millisecond; the times include that, the terminal emulation
in the harness and process start-up.

### Controls

- **Isolation:** each process gets an empty environment plus `PATH`, `LANG` and `TERM`,
  and its own `HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`,
  `XDG_DATA_HOME`, `K9S_CONFIG_DIR`, `K9RS_CONFIG_DIR`, `K9RS_STATE_DIR`,
  `SOFKA_CONFIG_DIR` and `KUBECONFIG` (a copy of the cluster's), all new directories under
  the target directory. k9s gets a `config.yaml` with `skipLatestRevCheck: true` and
  `ui.splashless`/`ui.logoless`. No program sees your configuration, state or
  `~/.kube/config`; the xtask fails if the SHA-256 or modification time of
  `~/.kube/config` changes and records both.
- **Cold caches:** every process starts with empty directories, so no program has a
  discovery or API cache on disk. The operating system's file cache is not cleared.
- **Order:** one warm-up round (discarded), then 10 rounds. The order of the programs
  rotates by one each round, so each runs first, second and third equally often. The
  harness waits until a process has exited before it starts the next.
- **Keys** are written to the terminal the way a terminal sends them, one write per key
  or pasted word, with no pause in between.
- **Terminal queries:** the harness answers device-attribute, cursor-position and
  colour queries as a dark terminal would. sofka asks for the background colour at start
  (to pick a light or dark skin); without an answer it would wait for a timeout.
- **Cluster:** KWOK (`kwokctl`, docker runtime): 20 fake nodes, pods spread over 10
  namespaces, 5 StatefulSets of 2 replicas created first. The benchmark starts when every
  pod is `Running`, so nothing changes during the runs except node heartbeats.

## Reproduce

```sh
# sofka, built from its source without the update check (this is how it was built here):
git clone https://github.com/nklmilojevic/sofka && git -C sofka checkout 91ad233
CARGO_TARGET_DIR="$CARGO_TARGET_DIR/sofka" \
  cargo build --release --features no-update-check --manifest-path sofka/Cargo.toml

cargo xtask bench --compare                       # 1,500 pods, all three programs, 10 rounds
cargo xtask bench --compare --pods 10000
cargo xtask bench --compare --pods 50000 --runs 5
cargo xtask bench --compare --tools k9s,k9rs      # a subset
cargo xtask bench --compare --k9s /path/to/k9s --sofka /path/to/sofka --keep
```

It needs `kwokctl`, `kubectl` and a container runtime. It builds the release `k9rs`
(the profile releases are built with; `dist` inherits `release` unchanged) and the test
binary before creating the cluster, so no build runs while measuring. The results go to
`$CARGO_TARGET_DIR/bench/compare-<pods>-<time>.json` (every run, the machine, load
averages, binary hashes and versions, the statistics) and a `.md` table next to it. The
cluster is deleted at the end, on failure and on Ctrl-C, unless `--keep` is given.

`cargo test -p k9rs-e2e --test it compare::fake_smoke` runs the same driver once against
the fake API server (k9rs, and k9s if it is on `PATH`); it is part of `cargo xtask ci`.

## Limits

- **KWOK pods have no logs, metrics or containers.** No metrics server runs, so CPU and
  memory columns are empty and nothing is polled for them; the pods' objects are small
  (no `managedFields` beyond KWOK's, no real status churn). Real clusters cost more.
- **One machine**, shared: other builds ran on it during the measurements, and the load
  averages before each run are in the JSON. The numbers compare these three builds on
  this machine at that time, not the programs in general.
- **RSS means different things** on macOS (`ps -o rss`: resident pages, including shared
  ones, excluding compressed memory) and Linux (`VmRSS`). Compare programs on one system,
  not numbers across systems. Five seconds after start is not a steady state.
- **The titles mean slightly different things.** k9s counts the rows of its table model,
  k9rs the rows that pass the filter, sofka the rows of its list; each may be updated
  before every row is drawn. Ready means "the count and 20 rows are on screen", not "every
  row is rendered".
- **The filters differ.** k9s treats the text as a regular expression, k9rs as a regular
  expression with smart case, sofka as words matched as contiguous text. The step is the
  same task, not the same algorithm.
- **Different work.** The programs show different columns, start different watches,
  refresh on different schedules and ask different permission questions at start. The
  benchmark measures the task, not any one implementation choice.
- **Ten runs** give medians and ranges; the p95 of ten values (in the JSON) is not a
  reliable tail estimate.
- **Builds differ:** k9s is the Homebrew build (Go), k9rs and sofka were built from source
  with their own release profiles (both thin LTO, stripped).
