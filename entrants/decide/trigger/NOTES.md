# decide / trigger

## Method

Event-triggered delivery with a hold cap. On every `decide` request, if delivery is allowed
(`pending.cells > 0`, `pending.transients > 0`, or `animations_changed`), the entrant delivers when
(1) the latest frame carried no significant change (`recent_changes_t` does not end at the latest
`recent_frames_t` entry) or the trigger is `wake` — `settled: true`; (3) every cell that still differs
from the baseline lies inside an `animations` rect, so nothing but motion is left — `settled: true`;
or (2) `cap_ms` has passed since `pending.first_t` — `settled: false`. Otherwise it holds with
`wake_t = pending.first_t + cap_ms`. Condition 3 uses the entrant's own copy of the baseline: it asks
for the `cells` input, keeps the last 64 frames, and when `deliveries` increases it takes the frame
current at `baseline_t` as the new baseline (the `prime` frame after a `reset`). When a delivery would
land before `baseline_t + limits.min_delivery_ms`, it holds with `wake_t` at that floor instead, so the
harness never has to defer it. No randomness, no clock reads; every decision uses request fields only.

## Build and run

Rust (tested with cargo 1.99.0), one dependency (`serde_json`):

```sh
cd entrants/decide/trigger
cargo build --release --offline   # drop --offline if the crates are not cached
```

`entrant.json` `command` is `./target/release/trigger`. Source: `src/main.rs`.

```sh
python3 mock/mock_harness.py entrants/decide/trigger --json entrants/decide/trigger/report.json
python3 mock/mock_harness.py entrants/decide/trigger --frames mock/beacon-live-2026-10-12.frames.ndjson --oracle mock/beacon-live-2026-10-12.oracle.ndjson
```

## Mock results (default `cap_ms=150`)

Built-in scenarios (`report.json`):

| Scenario | Violations | Deterministic | Deliveries | Peak/s | Deferred | Settled | Without pending | Scripted | Missed | Latency p50 / p95 / max ms | False settles | Idle violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| beacon | 0 | yes | 6 | 3 | 0 | 6 | 1 | 4 | 0 | 40 / 80 / 80 | 0 | 0 |
| idle | 0 | yes | 2 | 1 | 0 | 2 | 1 | 1 | 0 | 150 / 150 / 150 | 0 | 1 |
| spinner-ends | 0 | yes | 2 | 1 | 0 | 2 | 1 | 1 | 0 | 150 / 150 / 150 | 0 | 0 |
| multi-phase | 0 | yes | 4 | 2 | 0 | 4 | 0 | 2 | 0 | 150 / 150 / 150 | 2 | 0 |
| progress | 0 | yes | 26 | 5 | 0 | 26 | 0 | 51 | 0 | 150 / 150 / 150 | 0 | 0 |
| scroll-log | 0 | yes | 20 | 5 | 0 | 20 | 0 | 20 | 0 | 150 / 150 / 150 | 0 | 0 |

Real recording `beacon-live-2026-10-12` (Zellij, 57 frames):

| Scenario | Violations | Deterministic | Deliveries | Peak/s | Deferred | Settled | Without pending | Scripted | Missed | Latency p50 / p95 / max ms | False settles | Idle violations |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| beacon-live | 0 | yes | 5 | 2 | 0 | 5 | 1 | 4 | 0 | 91.6 / 131.6 / 131.6 | 0 | 0 |

Response time per request (mock round trip, includes pipe I/O): p50 0.06–0.35 ms, max 1.2 ms across
all runs; the 50×50 live recording is the slowest at p50 0.35 ms because each request carries a full
frame. This is well inside a 10 ms burst cadence.

Parameter spot checks (`--once`, all scenarios): `cap_ms` = 10, 1000, 4999, 5000 all give
violations=0.

Reading the numbers:
- The one `without_pending` delivery in beacon, idle, spinner-ends and the live beacon is the
  `animations_changed` delivery spec §6.3 allows before the first delivery (spinner/clock on screen).
  In `idle` it lands at 1.0 s, inside the scripted idle stretch: that is the one idle violation.
- `multi-phase` false settles: the source re-sends identical chrome 50 ms after drawing it, so
  condition 1 fires before the content arrives. That is the method's blind spot by design.
- `progress` and `scroll-log`: frames keep changing faster than the floor, so the 150 ms cap wake fires
  between frames and delivers at the 200 ms floor rate (peak 5/s). Those wakes count as condition 1
  (see Assumptions), so they are marked settled although the bar is still moving.

## Assumptions

- **Wake is settled even when the cap has passed.** The packet puts `trigger == "wake"` in condition 1
  and says condition 1 delivers `settled: true`. The only wake this entrant arms is
  `first_t + cap_ms`, so a wake usually coincides with condition 2. I follow the packet literally:
  a wake means no frame arrived since the latest one, which on Zellij (no frames when nothing changes)
  is real quiet. Condition 2 (`settled: false`) therefore fires only on a `frame` trigger whose frame
  carried a change after the cap. Precedence is 1, then 3, then 2.
- **Condition 3 uses the cell view, not the area approximation.** It compares every cell of the latest
  frame (grapheme plus resolved style) against the entrant's baseline and requires each differing cell
  to lie in some `animations` rect. Pending cells are a subset of the differing cells, so this is a
  sufficient (stricter) test for "animations cover every pending cell". It also requires
  `pending.cells > 0` and at least one differing cell, so it never fires vacuously. Without cells
  (`image` sources, or a baseline the entrant could not reconstruct) condition 3 is off.
- **Baseline tracking.** A delivery is detected when `deliveries` increases. The new baseline is the
  latest frame seen with `t <= baseline_t`. In live mode, where spec §5 says the baseline is the frame
  current at collection time, this can lag; the only effect is that condition 3 may not fire.
- **Rate floor.** Instead of answering `deliver` and letting the harness defer, the entrant holds with
  `wake_t = baseline_t + min_delivery_ms` (spec §6.3 suggests this). The decision is made again at
  that wake, so the timing is the same and `deferred` stays 0.
- **Harness cap guard.** The hold deadline is `first_t + min(cap_ms, 4999 ms)`. Spec §6.3 records a cap
  violation when changes "stay pending for 5 s"; the mock counts exactly 5 s as a violation
  (`t - first_t >= 5 s`), so `cap_ms = 5000` would otherwise trip it. The guard only matters for
  `cap_ms >= 5000`.
- **Animation-only deliveries.** When only `animations_changed` makes delivery allowed, condition 1 still
  delivers (the method says "when any of these holds and delivery is allowed"). That causes the
  `without_pending` delivery above.
- Unknown request types are answered with `{"type":"error",...}` so the one-line-per-request rule holds.
  Unknown fields are ignored. Short rows or missing style runs are treated as blank cells with an
  unknown style.

## Mock discrepancies

- After the last frame the mock fires at most one armed wake (`DecideRun.finish`). If that wake is
  answered with another `hold` (for example a cap wake that lands before the delivery floor), the mock
  stops, while spec §5 keeps time running. Seen with `cap_ms=10` on `progress`: the final `done` change
  at 5.1 s is reported missed because its delivery was held to the floor at 5.2 s. Not reached with
  the default parameters.

## With real recordings

- Measure how often the cap wake fires while frames are still arriving at a regular cadence
  (progress bars, log tails). There the "wake means quiet" reading over-reports `settled`; a check
  that the gap since the last frame exceeds the recent frame interval would fix it, at the cost of
  changing the method.
- In the live beacon recording settled deliveries arrive 90–130 ms after a change, because the next
  spinner frame (zero significant delta) triggers condition 1. On screens without a spinner, Zellij
  sends no further frame, so latency is `cap_ms`; the sweep should show whether a smaller `cap_ms`
  costs anything on bursty redraws like `multi-phase`.
- Check how often condition 3 fires on real output. On the mock (oracle `separate`) it never decides a
  delivery; it matters only when `separate` passes changes that sit inside its own animation rects.
