# Benchmark: k9s, k9rs and sofka

Method: sofka's k9s benchmark (`scripts/benchmark-k9s.py` and `docs/benchmark-k9s.md` of
[sofka](https://github.com/nklmilojevic/sofka) at `91ad233`, MIT OR Apache-2.0, Copyright (c)
2026 Nikola Milojević), reimplemented in Rust and extended to three programs.

_Measured 2 January 2027 on one laptop against KWOK clusters. These numbers compare three
builds on one machine; they do not establish a general advantage of any program._

## Results

Medians of 10 runs per program (one process each, after a discarded warm-up round), with
the range. Times run from starting the process, or from the first key, until the screen
shows the result. Lower is better; **bold** marks the best median in a row.

- **Machine:** MacBook Pro (MacBookPro18,1), Apple M1 Pro with 10 cores, 32 GiB, macOS
  (Darwin 25.2.0), Docker for KWOK's control plane on the same machine.
- **Programs:** k9s 0.51.0 (Homebrew, commit `558caaf`); k9rs 0.1.0 (the `v0.1.0` code,
  release profile, `sha256 29025bd6…`); sofka 0.44.1 (`91ad233`, release profile with
  `--features no-update-check`). The JSON files record every hash, size and version.
- **Load:** other builds ran on this machine earlier that hour. The 10,000- and
  50,000-pod runs took place when it was quiet (1-minute load average 2.4–7.5 on 10
  cores). The 1,500-pod run began while it was still busy (load 37, falling to 3.6); the
  rotating order gives every program the same share of the busy rounds. Two earlier runs
  at 1,500 and 10,000 pods under heavier load (1-minute load average 24–56) ranked the
  three programs the same way for start-up, memory, the filter and `:statefulsets`; they
  are not reported here.

### 1,500 pods

1,510 pods (1,500 bare pods and 5 StatefulSets of 2); ready at 1,434.

| Median (min–max) | k9s | k9rs | sofka |
|---|--:|--:|--:|
| Pods view ready, ms | 508 (495–558) | 184 (176–197) | **155** (147–163) |
| Title counts every pod, ms | 508 (495–558) | 184 (176–197) | **157** (147–173) |
| Filter for one pod, ms | 138 (121–176) | **22** (7–28) | 28 (19–32) |
| Clear the filter, ms | 61 (60–64) | **17** (13–19) | 22 (19–23) |
| `:statefulsets`, ms | 347 (344–352) | 32 (17–34) | **19** (11–27) |
| RSS 5 s after ready, MiB | 162 (157–170) | 64 (61–73) | **59** (59–60) |
| CPU time until ready, s | 0.56 (0.5–0.6) | **0.15** (0.1–0.2) | **0.15** (0.1–0.2) |
| CPU after ready, % of a core | 6.9 (3.3–7.6) | 0.8 (0.2–0.8) | **0.3** (0.0–0.3) |
| `--version`, ms (100 runs) | 44 (42–48) | 6.9 (5.5–7.5) | **5.3** (4.9–6.5) |
| `--help`, ms (100 runs) | 44 (42–50) | 7.0 (5.5–8.0) | **5.4** (5.1–17) |

### 10,000 pods

10,010 pods; ready at 9,509.

| Median (min–max) | k9s | k9rs | sofka |
|---|--:|--:|--:|
| Pods view ready, ms | 2,600 (2,593–2,653) | 684 (662–714) | **621** (604–655) |
| Title counts every pod, ms | 2,600 (2,593–2,653) | 684 (662–714) | **650** (638–690) |
| Filter for one pod, ms | 546 (513–658) | **40** (28–46) | 143 (139–150) |
| Clear the filter, ms | 89 (87–95) | **16** (15–20) | 26 (23–30) |
| `:statefulsets`, ms | 346 (343–351) | 33 (18–37) | **18** (11–26) |
| RSS 5 s after ready, MiB | 552 (528–570) | **124** (116–131) | 256 (256–257) |
| CPU time until ready, s | 3.1 (2.9–3.1) | **0.7** (0.7–0.7) | 0.8 (0.8–0.8) |
| CPU after ready, % of a core | 18.9 (18.2–21.7) | 0.8 (0.7–1.0) | **0.7** (0.3–0.8) |
| `--version`, ms (100 runs) | 45 (44–62) | 7.0 (5.5–9.5) | **5.9** (5.1–7.7) |
| `--help`, ms (100 runs) | 45 (44–50) | 7.0 (5.6–8.4) | **5.9** (5.3–7.2) |

### 50,000 pods

50,010 pods; ready at 47,509. This is the largest size run; every run of every program
finished without error.

| Median (min–max) | k9s | k9rs | sofka |
|---|--:|--:|--:|
| Pods view ready, ms | 11,077 (10,942–11,131) | 3,765 (3,672–4,255) | **2,962** (2,865–3,097) |
| Title counts every pod, ms | 11,077 (10,942–11,131) | 3,765 (3,672–4,255) | **3,049** (2,994–3,214) |
| Filter for one pod, ms | 2,413 (2,217–3,358) | **35** (23–46) | 809 (781–852) |
| Clear the filter, ms | 259 (255–423) | **18** (13–23) | 61 (59–86) |
| `:statefulsets`, ms | 347 (345–525) | **32** (18–37) | 35 (23–38) |
| RSS 5 s after ready, MiB | 2,291 (2,094–2,417) | **370** (359–382) | 1,222 (1,219–1,232) |
| CPU time until ready, s | 15.2 (14.7–15.3) | **3.4** (3.3–3.4) | 4.7 (4.6–4.8) |
| CPU after ready, % of a core | 80.4 (77.9–96.2) | **0.8** (0.8–3.3) | 2.1 (1.6–3.5) |
| `--version`, ms (100 runs) | 44 (42–49) | 6.5 (5.1–7.2) | **5.2** (4.8–6.4) |
| `--help`, ms (100 runs) | 44 (42–46) | 6.6 (5.2–8.7) | **5.2** (4.8–6.8) |

### Reading the numbers

- **k9rs against k9s:** k9rs is ahead in every row at every size. At 50,000 pods it shows
  the pods 2.9× sooner, filters 69× faster, opens StatefulSets 11× faster, and uses 16 % of
  the memory and 22 % of the CPU to get there. After start-up k9s kept about 80 % of a
  core busy; k9rs used under 1 %.
- **k9rs against sofka, where k9rs loses:** sofka shows the pods view sooner at every size:
  19 % at 1,500 pods, 10 % at 10,000 and 27 % at 50,000 (3.8 s against 3.0 s). It opens
  StatefulSets about 14 ms sooner at 1,500 and 10,000 pods (the ranges overlap). It uses
  less memory at 1,500 pods (59 against 64 MiB) and less CPU after start-up at 1,500 and
  10,000 pods. Its `--version` and `--help` return 1–1.6 ms sooner at every size.
- **k9rs against sofka, where k9rs wins:** filtering (3.6× faster at 10,000 pods, 23× at
  50,000), clearing the filter, memory from 10,000 pods on (48 % of sofka's at 10,000, 30 %
  at 50,000), CPU to start at 10,000 and 50,000 pods (3.4 s against 4.7 s at 50,000) and
  CPU after start-up at 50,000 pods.
- **Ready versus every pod:** sofka's title count grows during start-up: it read 47,525 to
  48,758 of 50,010 pods when it passed the 95 % threshold, and counted every pod 3 ms
  (1,500 pods) to 87 ms (50,000) later. k9s and k9rs counted every pod at their first
  count, so both rows are the same for them. The second row is the fairer comparison of
  start-up.
- **Spread:** the ranges of start-up and memory do not overlap between any two programs at
  any size, so those differences hold for these runs. The short steps and small CPU figures
  vary more: k9rs's and sofka's ranges overlap for `:statefulsets` at every size, for the
  filter at 1,500 pods, for CPU to start at 1,500 pods and for CPU after start-up at every
  size, so ten runs do not separate them there. The command rows differ by about a
  millisecond, a difference in process start-up.
- **What this does not show:** which program does more useful work. The three show
  different columns and start different watches; see Limits.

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
   **Title counts every pod** is the same clock, until the title first counts all of them
   (watched while waiting for the RSS samples).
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
cargo xtask bench --compare --pods 50000
cargo xtask bench --compare --runs 5              # fewer rounds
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

- **KWOK pods have no containers, logs or metrics.** No metrics API is served, so the
  CPU and memory columns stay empty, and a pod's status does not change once it runs. A
  real cluster adds logs, metrics, events and status churn, which this does not load.
- **One machine, shared earlier:** other builds ran on it before and at the start of the
  1,500-pod run; the load average before each run is in the JSON. The numbers compare
  these three builds on this machine at that time, not the programs in general.
- **RSS is measured differently** on macOS (`ps -o rss`, the resident size, which leaves
  out memory the system has compressed) and Linux (`VmRSS`). Compare programs on one
  system, not numbers across systems. Five seconds after ready is not a steady state.
- **Each title is the program's own count**, and a program may draw it before every row.
  Ready means "the count and 20 status rows are on screen", not "every row is drawn".
- **The filters differ:** k9s and k9rs treat plain text as a regular expression; sofka
  looks for it as text and takes a regular expression only between slashes. The step is
  the same task, not the same algorithm.
- **Different work:** the programs show different columns, start different watches,
  refresh on different schedules and make different requests at start. The benchmark
  measures the task, not any one design choice.
- **Ten runs** give medians and ranges; the p95 of ten values (in the JSON) is not a
  reliable estimate of the tail.
- **Builds differ:** k9s is the Homebrew build (Go); k9rs and sofka were built here with
  their own release profiles (both thin LTO and stripped; k9rs also with one codegen
  unit).
- **Not measured:** scrolling, log views, memory after a long session, and the API
  requests each program makes.
