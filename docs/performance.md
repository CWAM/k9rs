# Performance

_Measured 2026-12-22 against the bundled fake API server, not a real cluster._

The [Phase 1 exit criteria](ROADMAP.md) are defined on KWOK. These numbers are a
stand-in that runs anywhere; **no criterion is formally verified yet**.

## Phase 1 criteria at 50 000 pods

| Criterion | Result | Verdict |
|---|---|---|
| First rows ≤ 1 s after watch sync | 1.67 s | **Fail** |
| Scrolling ≥ 30 FPS | 29.3 FPS (redraws are capped at one per 33 ms, so 30.3 is the maximum) | **Marginal fail** |
| Filter results ≤ 100 ms after a keystroke | mean 69 ms, max 73 ms (4 keystrokes) | Pass |
| RSS under half of k9s | k9rs: 1.16 GiB loaded. k9s not measured | **Unknown** |
| No list calls in steady state | 0 lists of watched resources | Pass, except that `metrics.k8s.io` is polled (it has no watch) |

100 000 pods could not be measured: the machine ran out of memory (the fake
server alone reached 3.9 GB and `k9rs` 2 GB before the kernel stopped the run).

## Before and after

One run each, 50 000 pods. "Before" is `main` as of wave6/wire plus the
benchmark instrumentation. "After" also includes the two changes below **and**
the later merge of wave6/nav and wave6/dedupe, so not every difference is due to
the performance work.

| Metric | Before | After |
|---|--:|--:|
| Launch → first rows | 6054 ms | 4646 ms |
| Launch → watch synced | 3990 ms | 2971 ms |
| Watch synced → first rows | 2063 ms | 1674 ms |
| RSS after loading | 1728 MiB | 1158 MiB |
| RSS at the end of the run | 2633 MiB | 1222 MiB |
| Filter keystroke → screen, mean / max | 841 / 1269 ms | 69 / 73 ms |
| `j` → screen, p50 / p95 | 32 / 34 ms | 33 / 34 ms |
| Held `j` (1000 keys at 60 Hz) | 29.6 FPS | 29.3 FPS |
| 1000 rows with `PgDn` | 64 ms | 64 ms |
| CPU, idle (one core = 100 %) | 15 % | 16 % |
| CPU, 100 pod updates/s | 174 % | 26 % |
| Frames/s during those updates | 1.4 | 17.1 |
| `j` → screen during updates, p50 / p95 | 495 / 1775 ms | 33 / 34 ms |
| Pod list pages to load | 101 | 101 |
| Lists in steady state (without metrics) | 0 | 0 |

At 20 000 pods (the regression guard's size) the final build takes 531 ms from
sync to first rows, holds 30.1 FPS and uses 505 MiB.

## What changed

1. **Incremental table rows** (`k9rs-tui`, `row_index.rs`). Every delta used to
   copy the whole row store while a sort job held it, then sort everything
   again; under steady updates each job was superseded before it finished. Rows
   are now shared, moved by binary search, and only a sort or filter change or a
   bulk delta recomputes. Text comparison no longer allocates. Filters run
   inline up to 150 000 rows: nothing wakes the UI when a background job ends,
   so an asynchronous result waited for the next one-second tick.
2. **One copy of each object** (`k9rs-kube`, `live.rs`).
   `SharedSubscription::recv_shared()` hands the view the reflector's own
   `Arc`s; the initial sync no longer queues a deep copy of every object.

## Where the time and memory still go

* **Rendering rows.** Turning 50 000 objects into rows takes about 1.1 s on the
  live task, most of the 1.67 s from sync to screen. Rendering in parallel, or
  only what is shown plus sort keys, would be the next step.
* **Metrics polls.** Each poll re-renders every row (0.9–1.2 s of one core,
  holding the view's object lock) even if few values changed. This is the idle
  CPU. Only rows whose usage changed should be rendered.
* **Memory** is about 23 KiB per pod. Objects are `serde_json::Value` trees,
  which are expensive for small maps, and rows duplicate strings and labels.
  The synthetic pods are small: expect more with real ones.
* **Scrolling** sits at the redraw cap. Passing the criterion strictly needs a
  shorter render interval (or a lower threshold).

## Method

* Hardware: 2 vCPUs (Intel Xeon 2.10 GHz), 7.8 GiB RAM, no swap, Linux 6.18,
  rustc 1.97.0. The machine was shared with other builds at times; load average
  was below 2 when the runs started.
* The release `k9rs` binary runs with `-A` in a 220×40 pseudo-terminal. The fake
  API server runs in the test process, so it competes for the same two cores.
  Lists are paginated; metrics are served.
* A frame is one terminal draw. Latencies are from writing the key to the screen
  changing, polled every millisecond, so they include up to 33 ms of frame
  pacing.
* RSS is `VmRSS` and CPU is `utime + stime` of the `k9rs` process.
* "Watch synced" and "first rows drawn" are log events written with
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
