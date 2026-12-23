# Performance

_Measured 2026-12-22 against the bundled fake API server, not a real cluster._

The [Phase 1 exit criteria](ROADMAP.md) are defined on KWOK. These numbers are a
stand-in that runs anywhere; **no criterion is formally verified yet**.

## Phase 1 criteria at 50 000 pods

Median of 3 runs, with the range.

| Criterion | Result | Verdict |
|---|---|---|
| First rows ≤ 1 s after watch sync | 345 ms (321–361) | Pass |
| Scrolling ≥ 30 FPS | 30.1 FPS (29.3–30.1); redraws are capped at one per 33 ms, so 30.3 is the maximum | **At the cap**: one run of three was below 30 |
| Filter results ≤ 100 ms after a keystroke | mean 91 ms (90–137), slowest keystroke 97 ms (93–192) | **Marginal**: one run of three was over |
| RSS under half of k9s | k9rs: 1.17 GiB loaded, 1.29 GiB at the end. k9s not measured | **Unknown** |
| No list calls in steady state | 0 lists of watched resources | Pass, except that `metrics.k8s.io` is polled (it has no watch) |

100 000 pods have not been measured since an earlier attempt ran out of memory
(the fake server alone reached 3.9 GB and `k9rs` 2 GB). The fake server has no
lower-memory mode.

## Before and after

Medians of 3 runs each on the same machine on the same day. "Before" is `main`
at `d98f03c`; "after" adds the changes below.

| Metric | Before | After |
|---|--:|--:|
| Launch → first rows | 4061 ms | 3322 ms |
| Launch → watch synced | 2516 ms | 3000 ms |
| Watch synced → first rows | 1544 ms | 345 ms |
| Watch synced → every row rendered | 1544 ms | 1078 ms |
| RSS after loading | 1156 MiB | 1197 MiB |
| RSS at the end of the run | 1207 MiB | 1323 MiB |
| Filter keystroke → screen, mean / max | 82 / 111 ms | 91 / 97 ms |
| `j` → screen, p50 / p95 | 33 / 34 ms | 33 / 34 ms |
| Held `j` (1000 keys at 60 Hz) | 29.3 FPS | 30.1 FPS |
| 1000 rows with `PgDn` | 61 ms | 65 ms (one run: 296 ms) |
| CPU, idle (one core = 100 %) | 19 % | 9 % |
| CPU, 100 pod updates/s | 26 % | 19 % |
| Frames/s during those updates | 17.0 | 18.6 |
| Lists in steady state (without metrics) | 0 | 0 |

"Launch → watch synced" was 2.5, 3.0 and 2.5 s before and 3.0, 2.5 and 3.2 s
after. The changes do not touch the list requests, so this is probably noise,
but it was not isolated.

## What changed

1. **First screen first** (`live.rs`). A large initial list renders the 500 rows
   that sort first by name, sends them, then renders the rest on a blocking
   thread, split over the cores. Rendering it on a runtime worker held back the
   frame for the whole render.
2. **Metrics polls patch cells** (`Descriptor::render_metrics`). Only the metric
   columns are recomputed, only rows whose usage changed are sent, and the
   object lock is held just long enough to collect `Arc`s.
3. **Shared rows.** `Delta` carries `Arc<Row>`, so the table no longer copies
   the rows it receives.
4. **Background results wake the app** (`Root::with_wake`), so filtering and
   sorting leave the UI task above 20 000 rows (was 150 000). This costs some
   filter latency and keeps input responsive meanwhile.
5. Text sorting no longer allocates; multi-namespace, mixed-kind and node pod
   watches share the reflector's objects.

## Where the time and memory still go

Memory per pod, from a one-off measurement of 20 000 pods (884 bytes of JSON
each, glibc, RSS deltas):

| Part | Bytes per pod |
|---|--:|
| The object as a `serde_json::Value` | 11 200 |
| The rendered row | 2 600 |
| Table key index | 340 |
| Store map | 160 |
| The same object as compact JSON text, for comparison | 920 |

* **Objects** are the largest part: small JSON maps are expensive. Keeping them
  as compact bytes or typed structures, parsed on demand, is the change that
  would matter. `serde_json`'s `preserve_order` maps may be smaller (not
  measured) but change the key order of the YAML view.
* **Rows** repeat strings (`Gvr` in every key) and labels already in the object.
* The parts above do not add up to the process's roughly 24 KiB per pod. The
  rest is probably allocator overhead from the initial list; not measured.
* **RSS rose slightly** with this round: the row cache for metrics patching and
  the rows replaced on every poll are the likely causes (not verified).
* **Metrics polls** still take 0.3–0.5 s of one core per poll at 50 000 pods.

### After merging with main (2026-12-23, one run)

`cargo xtask bench --fake --pods 50000` after the round was merged with the
wave 7 fixes: first rows 325 ms after watch sync, every row 832 ms after
sync, 2.8 s from launch to first rows, RSS 1267 MiB loaded. One run only, so
read it as "no regression", not as a new median. The partial first screen
(500 rows) is now drawn only on a table's first sync, not on every relist.

## Method

* Hardware: 2 vCPUs (Intel Xeon 2.10 GHz), 7.8 GiB RAM, no swap, Linux 6.18,
  rustc 1.97.0, default release profile. Load average was below 2 when the runs
  started.
* The release `k9rs` binary runs with `-A` in a 220×40 pseudo-terminal. The fake
  API server runs in the test process, so it competes for the same two cores.
  Lists are paginated; metrics are served.
* A frame is one terminal draw. Latencies are from writing the key to the screen
  changing, polled every millisecond, so they include up to 33 ms of frame
  pacing.
* RSS is `VmRSS` and CPU is `utime + stime` of the `k9rs` process.
* "Watch synced", "first rows drawn" and the flush that renders every row are log events written with
  `K9RS_PROFILE=1`, which also logs the duration of each batch of row updates.

## Reproducing

```sh
cargo xtask bench --fake                  # 50k and 100k pods
cargo xtask bench --fake --pods 20000     # one size
# release-only regression guard (20k pods, generous budgets)
cargo test --release -p k9rs-e2e --test scale -- --ignored regression_budgets
```

Results go to `target/bench/fake.jsonl` and `target/bench/fake.md`.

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
