# Performance

_Measured 2026-12-27 against the bundled fake API server, not a real cluster._

The [Phase 1 exit criteria](ROADMAP.md) are defined on KWOK. These numbers are a
stand-in that runs anywhere. **Only the memory comparison with k9s has been measured on
KWOK** (2027-01-02, [below](#comparison-with-k9s)); no other criterion is verified there
yet.

## Phase 1 criteria at 50 000 pods

Median of 3 runs, with the range: release build with mimalloc, `cargo xtask
bench --fake`, two cores otherwise idle.

| Criterion | Result | Verdict |
|---|---|---|
| First rows ≤ 1 s after watch sync | 43 ms (28–45) | Pass |
| Scrolling ≥ 30 FPS | 59.8 FPS (59.6–59.9), with redraws capped at 60 a second | Pass |
| Filter results ≤ 100 ms after a keystroke | mean 59 ms (48–59), slowest keystroke 64 ms (51–64) | Pass on an idle machine; other load can push the slowest keystroke past it |
| RSS under half of k9s | 462 MiB loaded (452–465), 350 MiB at the end. k9s not measured here; on KWOK 370 MiB against k9s's 2,291 MiB ([below](#comparison-with-k9s)) | Pass on KWOK (macOS) |
| No list calls in steady state | 0 lists of watched resources | Pass, except that `metrics.k8s.io` is polled (it has no watch) |

## 50 000 and 100 000 pods

The same three runs (medians, 100 000 with ranges where they are wide), next to
what performance round 3 measured with glibc's allocator on a busier machine
(2026-12-25). The round 3 column is history: the two differ in the code, the
allocator and the load, so do not read the timings as a gain of any one change.

| Metric | 50k round 3 | 50k now | 100k round 3 | 100k now |
|---|--:|--:|--:|--:|
| RSS after loading, MiB | 603 | 462 | 1121, 1182 | 830 (647–835) |
| RSS at the end of the run, MiB | 726 | 350 | 1591, 1472 | 639 |
| RSS with a second view of the pods, MiB | | 397 | | 762 |
| Watch synced → first rows, ms | 105 | 43 | 222, 119 | 68 |
| Watch synced → every row rendered, ms | 1483 | 486 | 2989, 1084 | 983 (955–1424) |
| Launch → first rows, ms | 3224 | 1857 (1546–1958) | 5186, 3920 | 3444 |
| Filter keystroke → screen, mean, ms | 75 | 59 | 194, 100 | 130 (118–168) |
| Filter keystroke, slowest, ms | 97 | 64 | | 195 (167–195) |
| `j` → screen, p50, ms | 16 | 16 | 16 | 16 |
| Held `j`, FPS | 58.3 | 59.8 | 57.7 | 59.3 |
| CPU idle, % of one core | 7.3 | 5.1 | 15 | 9.5 |
| CPU, 100 pod updates/s, % | 14.3 | 14.3 | 21 | 20 |

Round 3 itself brought 50 000 pods from 1297 to 603 MiB and 100 000 from about
2.4 GiB to 1.15 GiB (packed objects, shared keys and labels; see below).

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

* About 9 KiB of RSS per pod after loading, at both sizes. The parts were not
  measured separately. A packed object is its JSON (about 900 bytes for these
  synthetic pods; real pods with `managedFields` are several times larger); the
  rest is rows, key indexes and allocator overhead. RSS does not grow over a
  run.
* Everything that needs an object's fields parses it: the first render,
  drill-down filters and mixed views (but not metrics polls).
* At 100 000 pods a filter keystroke that has to look at every row takes about
  110 ms to compute (the first letters, `Backspace`, fuzzy and regex filters);
  one that only adds to a plain word takes under 25 ms to reach the screen.
* At 100 000 pods every metrics poll (10 s) changes nearly all rows, and the
  view sorts and filters them all again: 170–220 ms on both cores, in the
  background.

## Filter keystrokes (2026-12-29)

Where a keystroke went: the rows' text is built for each one, and printing a
percentage through `{:.0}` was the largest part of that in the micro-benchmark.
Every keystroke also filtered every row. Now:

* a character that extends a plain word (no regex syntax, not fuzzy, not
  inverted) filters only the rows already shown. A word that could match inside
  an age (only `0-9smhdy` and the letters of `<unknown>`) is not narrowed once
  the clock has moved;
* cells are written into the text without allocating or formatting floats;
* a background job shares the row lists with the view instead of copying them.

The filter alone (`filter_latency`, median of 5 alternated runs, ms; rows next
to each other in memory, so the app is several times slower):

| Rows | Regex, all rows | Fuzzy, all rows | One more letter, 10 % of rows shown |
|---|--:|--:|--:|
| 50 000 before → after | 26.9 → 11.8 | 36.4 → 23.0 | 28.5 → 2.7 |
| 100 000 before → after | 52.4 → 24.6 | 75.6 → 45.6 | 54.9 → 3.0 |

End to end (`cargo xtask bench --fake`'s scenario, runs alternated between the
two binaries; median and range; 3 runs at 100 000, 5 at 50 000):

| Keystroke → screen, ms | 50k before | 50k after | 100k before | 100k after |
|---|--:|--:|--:|--:|
| Adding to a word, mean | 46 (44–60) | 13 (13–17) | 339 (216–586) | 14 (14–20) |
| Adding to a word, slowest | 49 (46–64) | 15 (15–31) | 702 (254–1217) | 17 (16–37) |
| `Backspace` (all rows), mean | 57 (43–78) | 46 (45–69) | 172 (97–325) | 175 (156–264) |

`Backspace` did not measurably change: in the app, reading the rows from memory
costs far more than what was saved, and a metrics poll may be recomputing at the
same time. So **the target of well under 100 ms at 100 000 pods is met only for
keystrokes that narrow**. Resident memory did not change beyond the run-to-run
spread (50 000 after loading lands near 350 or 450 MiB with either binary).

**First screen under a sort.** Picking the first 500 rows (release, 7 repeats,
synthetic pods of 370 bytes; real ones are larger):

| Sorted by | 50 000 | 100 000 |
|---|--:|--:|
| Name | 1 ms | 2 ms |
| Age | 186 ms | 375 ms |
| Restarts | 200 ms | 404 ms |
| Status | 226 ms | 456 ms |

It is significant, and nearly half of rendering every row (480 and 950 ms). It
is left as it is: each object is parsed to compute one column, and avoiding that
needs every column to say which fields it reads.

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

_Measured 2027-01-02 on KWOK with `cargo xtask bench --compare`: an Apple M1 Pro laptop
(macOS), k9s 0.51.0, k9rs 0.1.0, sofka 0.44.1, medians of 10 runs with the range. Method,
the 1,500- and 10,000-pod results and the limits are in [benchmark.md](benchmark.md)._

| Metric (50k pods, KWOK) | k9rs | k9s | sofka |
|---|--:|--:|--:|
| Start → pods view ready (title ≥ 95 %, 20 rows) | 3,765 ms (3,672–4,255) | 11,077 ms (10,942–11,131) | 2,962 ms (2,865–3,097) |
| Start → title counts every pod | 3,765 ms (3,672–4,255) | 11,077 ms (10,942–11,131) | 3,049 ms (2,994–3,214) |
| RSS 5 s after ready | 370 MiB (359–382) | 2,291 MiB (2,094–2,417) | 1,222 MiB (1,219–1,232) |
| Filter for one pod (`/`, name, `Enter` → one row) | 35 ms (23–46) | 2,413 ms (2,217–3,358) | 809 ms (781–852) |
| Clear the filter (`Esc` → every row) | 18 ms (13–23) | 259 ms (255–423) | 61 ms (59–86) |
| `:statefulsets` → 5 rows | 32 ms (18–37) | 347 ms (345–525) | 35 ms (23–38) |
| CPU time until ready | 3.4 s (3.3–3.4) | 15.2 s (14.7–15.3) | 4.7 s (4.6–4.8) |
| CPU in the ~6 s after ready, % of a core | 0.8 (0.8–3.3) | 80 (78–96) | 2.1 (1.6–3.5) |
| Scrolling FPS | not measured | not measured | not measured |

On this cluster k9rs used 16 % of k9s's memory, so the Phase 1 criterion "RSS under half
of k9s" holds on KWOK. sofka showed the pods view sooner than k9rs at every size
(27 % at 50,000 pods); k9rs filtered faster and used less memory from 10,000 pods on.
These numbers are from macOS (`ps -o rss`), the tables above from Linux (`VmRSS`) and the
fake API server, so the two sets do not compare directly. The rows differ from the
Phase 1 criteria: time is measured from starting the process, not from the watch sync,
and the filter includes typing the whole name.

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
