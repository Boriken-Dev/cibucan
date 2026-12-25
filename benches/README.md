# cibucan-benches

What a pass-through step costs per unit when it sits behind a plugin boundary, beside a plain function call and a
copy of the same bytes.

```bash
cargo bench -p cibucan-benches --bench pass
```

It ends with the time from feed to drain through `Chain` and inline on one thread (below).

## What is measured

- A pass-through step (`testing/plugins/pass`, the core's `PassStep`) loaded from its own library through Guatiao, as
  a host loads one. Its run is offered a batch and pulled; the units go to the next step, 1, 2 or 4 of them in a row.
- Every `offer` and every `pull` is timed by itself: one timer never spans two calls. A unit's cost is the sum of the
  stages' medians divided by the units in a batch. The timer's own cost is measured and shown, not subtracted.
- Units come from a pool: nothing is allocated while the rounds run (proved apart in
  `testing/proofs/tests/allocations.rs`).
- Cases: 64-byte units in batches of 16 and one at a time; one 1080p frame in three planes (3 110 400 bytes) and one
  4K frame (12 441 600 bytes) a unit. The step never touches the bytes: only the unit record (256 bytes) moves. Each
  unit carries an `order` apart from its `start` and a 32-byte detail.
- Beside them, a plain call of a function that takes and gives back the unit, and a copy of the unit's bytes.
- What a tee costs a unit: `share` (another read-only unit on the same pooled buffer, both given back), timed sixteen
  at a time, against `copy`, what a tee does for an owner that cannot share.

## Results

Machine: Snapdragon X2 Elite (12 cores, 4.03 GHz), 63 GB, Windows 11 Pro on ARM64, rustc 1.100.1, the `bench`
profile. Other builds were running on the machine at the time, which shows in the p99 figures. December 2026.

The timer here (`Instant`, Windows' performance counter) ticks every **100 ns**: a call that takes less reads as 0
or 100. The batch figures divide that tick by 16 and are the meaningful ones; the one-at-a-time figures are bounds,
not measurements.

| case | plain call | copy (p50) | 1 step | 2 steps | 4 steps |
| --- | --- | --- | --- | --- | --- |
| 64 B, batches of 16 | under the tick | under the tick | 38 ns | 75 ns | 150 ns |
| 64 B, one at a time | under the tick | under the tick | ≤ 200 ns | ≤ 400 ns | ≤ 800 ns |
| 1080p, 3 planes | under the tick | 78 µs | ≤ 200 ns | ≤ 400 ns | ≤ 800 ns |
| 4K, 3 planes | under the tick | 642 µs | ≤ 200 ns | ≤ 400 ns | ≤ 800 ns |

With the 256-byte unit (order, detail and share added), 22 December 2026, the same machine:

| case | 1 step | 2 steps | 4 steps | share, given back | a tee's copy (p50) |
| --- | --- | --- | --- | --- | --- |
| 64 B, batches of 16 | 31 ns | 62 ns | 125 ns | 31 ns | ≤ 100 ns |
| 64 B, one at a time | ≤ 200 ns | ≤ 400 ns | ≤ 800 ns | 38 ns | ≤ 100 ns |
| 1080p, 3 planes | ≤ 200 ns | ≤ 400 ns | ≤ 800 ns | 44 ns | 81 µs |
| 4K, 3 planes | ≤ 200 ns | ≤ 400 ns | ≤ 800 ns | 44 ns | 2.3 ms |

A share costs the same whatever the size; a copy of a 4K frame costs fifty thousand shares.

Per call, a batch of 16 is offered in about 500 ns (p99 1.1 µs) and pulled in about 100 ns (p99 200 ns): about 31 ns
and 6 ns per unit. One unit at a time, each offer and each pull reads one tick (p99 two). A step's cost does not
depend on the unit's size: a 4K frame crosses for the same price as 64 bytes, three thousand times less than copying
it once.

Again on 26 December 2026, the same machine, with other builds running, after the live contract (descriptions in
their place, drops, requests): a step's cost per unit is where it was, 38, 69 and 150 ns in batches of 16 for 1, 2 and
4 steps; one at a time and with pictures, one tick per call as before; a share 31 to 38 ns.

### Feed to drain

One 64-byte unit at a time, the next fed only once the one before reached the drain: each unit's trip, 2 000 timed
after 2 000 to warm. Inline is a host driving the runs on its own thread through `RunHandle` (no thread, no wait);
`Chain` is a thread for the feed, each stage and the drain, each waking the next (depth 1, batch 1).

| path | 1 step p50 | 1 step p99 | 2 steps p50 | 2 steps p99 |
| --- | --- | --- | --- | --- |
| inline on the caller's thread | 100 ns | 200 ns | 200 ns | 300 ns |
| through `Chain` | 0.9 µs | 10.3 µs | 17.8 µs | 89 µs |

A trip through `Chain` is the price of threads waking each other: one hop more is a sleeping thread more to wake, and
the operating system's wake-up, not the step, is what it measures. A host for which a unit's latency matters more than
spreading the work over cores drives the runs itself; the contract is the same either way.

## Reading it

- Batches are the way to cross often: the boundary's fixed cost (a call through the kind's table and its status) is paid
  once per batch.
- One at a time, a step adds at most about 200 ns per unit here, which is noise beside any work done on a frame.
- A finer figure for a single call needs a finer timer (a cycle counter); this bench keeps to `std`.
