# Performance

_Measured 2026-12-25 against the bundled fake API server, not a real cluster._

The [Phase 1 exit criteria](ROADMAP.md) are defined on KWOK. These numbers are a
stand-in that runs anywhere; **no criterion is formally verified yet**.

## Phase 1 criteria at 50 000 pods

Median of 3 runs, with the range.

| Criterion | Result | Verdict |
|---|---|---|
| First rows ≤ 1 s after watch sync | 105 ms (73–121) | Pass |
| Scrolling ≥ 30 FPS | 58.3 FPS (57.5–58.3), with redraws capped at 60 a second | Pass |
| Filter results ≤ 100 ms after a keystroke | mean 75 ms (73–81), slowest keystroke 97 ms (96–100) | **Marginal**: no headroom on the slowest keystroke, and a loaded machine exceeds it |
| RSS under half of k9s | 603 MiB loaded, 726 MiB at the end. k9s not measured | **Unknown** |
| No list calls in steady state | 0 lists of watched resources | Pass, except that `metrics.k8s.io` is polled (it has no watch) |

One run of the branch merged with the later feature work (quieter machine,
50 000 pods): 587 MiB loaded, 747 MiB at the end, first rows 60 ms after sync,
filter mean 46 ms (slowest 49 ms). The tables here are round 3's own runs.

## Before and after (performance round 3)

"Before" is `main` at `9a19318`. Both binaries were measured by the same
harness, alternating, on the same machine; other builds and tests were running
on it (load average 2 to 5 on two cores), so take the timings as rough and the
memory figures as solid. 50 000 pods: medians of 3 runs. 100 000 pods: one run
each, except where two are shown.

| Metric | 50k before | 50k after | 100k before | 100k after |
|---|--:|--:|--:|--:|
| RSS after loading, MiB | 1297 | 603 | 2427, 2384 | 1121, 1182 |
| RSS at the end of the run, MiB | 1306 | 726 | 2483, 2427 | 1591, 1472 |
| Watch synced → first rows, ms | 353 | 105 | 472, 507 | 222, 119 |
| Watch synced → every row rendered, ms | 1723 | 1483 | 2274, 2212 | 2989, 1084 |
| Launch → first rows, ms | 3316 | 3224 | 4689, 4961 | 5186, 3920 |
| Filter keystroke → screen, mean, ms | 122 | 75 | 119, 314 | 194, 100 |
| `j` → screen, p50, ms | 33 | 16 | 33 | 16 |
| Held `j`, FPS | 29.6 | 58.3 | 29.3 | 57.7 |
| CPU idle, % of one core | 6.4 | 7.3 | 13 | 15 |
| CPU, 100 pod updates/s, % | 12.4 | 14.3 | 19 | 21 |
| One metrics poll patching the rows, ms (one run) | 350 | 250 | | |

Idle and update CPU rose by one to two points: a metrics poll then parsed each
pod again (no longer, see below).

## Metrics polls without parsing (wave 11)

A poll used to parse every packed pod again to compute the `%CPU` and `%MEM`
columns. Each row now keeps what those columns read (the pod's summed requests
and limits), in single-kind and mixed-kind views. 50 000 pods, release builds,
`cargo xtask bench --fake`'s harness run alternately on two cores with other
load on the machine (load average 1 to 3), four runs each:

| | Before | After |
|---|--:|--:|
| Flush of one metrics poll, median of the polls of a run, ms (runs 3 and 4) | 295, 245 | 166, 114 |
| Same, typical values of runs 1 and 2, ms | 450, 250 | 180, 150 |
| CPU idle, % of one core | 6.9–7.4 | 4.2–4.6 |
| RSS after loading, MiB | 572–601 | 614–763 |

The kept fields cost memory (some tens of MiB at 50 000 pods). Filter and
scroll figures moved within the noise between runs. What a poll still costs is
walking the 50 000 rows and building their usage cells.

## What changed

1. **Objects are stored packed** (`k9rs_core::PackedObject`): compact JSON,
   parsed while a consumer needs it, instead of a `serde_json::Value` of about
   twelve times the size. Nothing is stripped, so YAML, `managedFields`, the
   last-applied diff and describe see what they saw before. One run each when
   the change was made: RSS 1272 → 744 MiB loaded, 1297 → 875 MiB at the end.
2. **Row keys share their `Gvr`, rows share label maps.** Measured together
   with the later changes, not on its own.
3. **Filtering** runs on all cores for tables of 8 000 rows and more, and no
   longer allocates per row. The filter alone (`cargo test --release -p
   k9rs-tui --lib filter_latency -- --ignored --nocapture`, load 4) at 50 000
   rows: 131 → 81 ms for a regex, 165 → 138 ms for a fuzzy pattern.
   `INTERACTIVE_THRESHOLD` stays at 20 000 rows, where filtering inline costs
   about 35 ms (regex) to 65 ms (fuzzy).
4. **Redraws are capped at 60 a second, not 30** (`k9rs.fps`, `--fps`). Frames
   are still drawn only when something changed. **Metrics polls** patch rows on
   a blocking thread, over all cores.
5. **`jaq` log filters** run on their own thread, so a heavy expression no
   longer freezes the view.

## Allocator and second views (final audit, 2026-12-26)

Two causes of memory growth were found and fixed. A new view of an already
synced watch (`:pods` again, a split pane, the nodes view) had the whole
snapshot parsed into `serde_json::Value`s under the reflector's lock and queued;
the channel now carries the store's packed objects. And rows built on many
threads and freed on another stayed behind in glibc's per-thread arenas; the
`k9rs` binary now uses mimalloc.

50 000 pods, release builds, same harness, load average under 3 on two cores.
"Second view" is the RSS after splitting the loaded view (`alt-v`).

| MiB of RSS (runs) | Loaded | End of run | Second view |
|---|--:|--:|--:|
| Before, glibc (2) | 604, 585 | 840, 741 | 1404, 1159 |
| Before, `MALLOC_ARENA_MAX=2` (2) | 494, 486 | 576, 518 | 1033, 901 |
| Shared snapshot, glibc (2) | 574, 620 | 833, 856 | 878, 893 |
| Shared snapshot, `MALLOC_ARENA_MAX=2` (2) | 482, 420 | 573, 523 | 602, 532 |
| Shared snapshot, mimalloc (3) | 455, 445, 435 | 359, 345, 356 | 425, 416, 419 |

With mimalloc, watch synced → every row rendered took 494–626 ms (glibc:
759–1203) and idle CPU 5.0–5.7 % (6–7 %); filtering, scrolling and churn were
within the noise. The mimalloc runs were made later than the others, on the
branch after merging `main`. The binary grows by 0.3 MiB. `k9rs-mcp` and the
library crates keep the system allocator.

## Custom resources follow the watch (wave 14)

A kind without a descriptor was shown from the server's `Table`, listed again
after every change (paged, at most once per interval). A custom resource now
takes its columns from `additionalPrinterColumns` of its definition and its
rows from a watch of whole objects. 5 000 objects in the fake API, one of them
changed 20 times, a second apart (`cargo test -p k9rs-e2e --test it
lists_of_a_large -- --ignored --nocapture`):

| `list` requests (each page of 500 counts) | To show the table | For 20 changes |
|---|--:|--:|
| Server `Table` (before; still so where the definition cannot be read) | 30 | 200 |
| Watch and printer columns | 10 | 0 |

The price is that whole objects are downloaded and kept, as for pods. Kinds with
no definition (built-ins without a descriptor, aggregated APIs) and columns
whose `jsonPath` is not supported still use the server's `Table`.

## Where the time and memory still go

* About 9 KiB of RSS per pod at 50 000 after loading. The parts were not
  measured again. A packed object is its JSON (about 900 bytes for these
  synthetic pods; real pods with `managedFields` are several times larger); the
  rest is rows, key indexes and allocator overhead. RSS no longer grows over a
  run at 50 000; 100 000 was not measured again.
* Everything that needs an object's fields parses it: the first render,
  drill-down filters and mixed views (but not metrics polls).
* At 100 000 pods a filter keystroke takes about 100–300 ms.

## Method

* Hardware: 2 vCPUs (Intel Xeon 2.10 GHz), 7.8 GiB RAM, no swap, Linux 6.18,
  rustc 1.97.0, default release profile.
* The release `k9rs` binary runs with `-A` in a 220×40 pseudo-terminal. The fake
  API server runs in the test process, so it competes for the same two cores.
  It builds its synthetic pods when they are listed, so 100 000 fit. Lists are
  paginated; metrics are served.
* A frame is one terminal draw. Latencies are from writing the key to the screen
  changing, polled every millisecond, so they include frame pacing.
* RSS is `VmRSS` and CPU is `utime + stime` of the `k9rs` process.
* "Watch synced", "first rows drawn", the flush that renders every row and the
  time of each metrics flush are log events written with `K9RS_PROFILE=1`.
* Before and after: build both binaries, then run the same harness with
  `K9RS_BIN=<binary>`.

## Reproducing

```sh
cargo xtask bench --fake                  # 50k and 100k pods
cargo xtask bench --fake --pods 50000     # one size
cargo xtask bench --fake --guard          # regression guard: 20k pods, generous budgets
```

Results go to `target/bench/fake.jsonl` and `target/bench/fake.md`. CI runs the
guard on Linux (the `scale` job); `cargo xtask ci` does not.

## Comparison with k9s

Not done: the machine these numbers come from has no Go toolchain and no
cluster. On real hardware, run `cargo xtask bench` (KWOK) and record both
programs:

| Metric (50k pods, KWOK) | k9rs | k9s |
|---|--:|--:|
| Watch synced → first rows | | |
| RSS at steady state | | |
| Filter keystroke → screen | | |
| Scrolling FPS | | |

The KWOK harness currently records only time to the first snapshot and RSS of
`k9rs-kube`; the other rows need a manual measurement.

## `jaq` log filters in a child process (wave 11)

A filter now runs in a child of the k9rs binary, so that switching it off
kills the evaluation. `crates/k9rs/tests/it/jaq_worker.rs` (`--release`,
`--ignored`), 100,000 JSON lines through `select(.level == "error") | .msg`,
three runs each, 2 cores:

| | first line after start | 100,000 lines |
|---|---|---|
| thread (before) | 0.6–4.2 ms | 1.11–1.21 s |
| child process | 3.8–5.6 ms | 0.25–0.27 s |

The child costs a few milliseconds to start. It is not slower per line: lines
and results cross the pipes in batches. The child's memory is not in this
measurement.
