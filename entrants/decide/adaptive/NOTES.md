# decide / adaptive

## Method

A quiet/cap rule whose windows follow the render rate. A delivery becomes due once nothing significant
has changed for the quiet window (`settled: true`, measured from `pending.last_t`), or once the cap
window has passed since `pending.first_t` (`settled: false`). Each run of consecutive frames less than
`fast_ms` apart at the newest end of `recent_frames_t` doubles both windows, once per fast interval.
When `fast_ms` passes with no new frame, the windows drop back to `quiet_ms` and `cap_ms`. Each `hold`
arms a wake at the earliest time a rule would fire if no further frame arrived. That time takes into
account the drop back to base windows `fast_ms` after the newest frame, so the entrant never waits on a
stale doubled window. If a delivery becomes due before `baseline_t + limits.min_delivery_ms`, the
entrant holds with a wake at that floor instead of answering `deliver`, so the harness never has to
defer. All decisions read only request fields: no clock, no randomness, no files.

### Exact rules

- **Recent frames.** Let `F = recent_frames_t` and `t` the request time. If `t - F[-1] >= fast_ms`,
  frames have slowed and `n = 0`. Otherwise `n` is the number of consecutive intervals
  `F[i] - F[i-1] < fast_ms`, counted backwards from the newest interval and stopping at the first
  interval `>= fast_ms`. `recent_frames_t` holds at most 32 entries, so `n <= 31`.
- **Windows.** `quiet = quiet_ms * 2^n`. `cap = min(cap_ms * 2^n, 4500 ms)`.
- **Return to base.** As soon as `fast_ms` has passed since the newest frame, `n = 0` and the base
  windows apply. One gap of at least `fast_ms` between frames also resets the count, because the
  backward count stops at that gap.
- **Due.** A delivery is due when `t - last >= quiet` (settled) or `t - start >= cap` (unsettled).
  `last` and `start` are the latest and earliest activity times: `pending.last_t` and `pending.first_t`,
  combined with the animation-stop times described next. If both rules hold, the delivery is settled.
- **Animations.** Only an animation leaving the list counts as activity: a rect in the previous
  request's `animations` that is missing from this one, while `animations_changed` is true. The entrant
  records when it saw that. An animation appearing never makes a delivery due; it travels with the
  next real delivery.
- **Nothing to deliver.** If there are no pending cells, no transients and no stopped animation, the
  answer is `hold` with `wake_t: null`.
- **Wake.** `D(n) = min(last + quiet(n), start + cap(n))`. With `n > 0` the wake is
  `min(D(n), max(F[-1] + fast_ms, D(0)))`; with `n = 0` it is `D(0)`. The wake is then raised to the
  floor if it falls below it, and is always at least `t + 1`.

## Build and run

```sh
./build.sh            # cargo build --release --offline (falls back to online); needs serde_json only
python3 ../../../mock/mock_harness.py .
```

`entrant.json` runs `./target/release/adaptive`. The entrant is written in Rust 2021 and requests no
frame fields (`inputs: []`), so it works on both `cells` and `image` sources.

## Mock results (default parameters: quiet 200, cap 1000, fast 50)

`python3 mock/mock_harness.py entrants/decide/adaptive --json entrants/decide/adaptive/report.json`.
The response time is the wall time per request, including the pipe round trip.

| Scenario | Frames | Violations | Det. | Deliveries (settled) | Peak/s | Deferred | Without pending | Missed | Latency p50 / p95 / max ms | False settles | Idle viol. | Resp. p50 / max ms |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| beacon | 61 | 0 | yes | 4 (4) | 2 | 0 | 0 | 0/4 | 200 / 240 / 240 | 0 | 0 | 0.04 / 0.38 |
| idle | 21 | 0 | yes | 1 (1) | 1 | 0 | 0 | 0/1 | 200 / 200 / 200 | 0 | 0 | 0.15 / 0.86 |
| spinner-ends | 28 | 0 | yes | 1 (1) | 1 | 0 | 0 | 0/1 | 200 / 200 / 200 | 0 | 0 | 0.05 / 1.33 |
| multi-phase | 7 | 0 | yes | 2 (2) | 1 | 0 | 0 | 0/2 | 200 / 200 / 200 | 0 | 0 | 0.14 / 0.82 |
| progress | 52 | 0 | yes | 5 (1) | 2 | 0 | 0 | 0/51 | 500 / 1000 / 1000 | 0 | 0 | 0.07 / 0.75 |
| scroll-log | 21 | 0 | yes | 4 (1) | 2 | 0 | 0 | 0/20 | 400 / 1000 / 1000 | 0 | 0 | 0.01 / 0.35 |

On `progress` and `scroll-log` the frames are 100 ms and 200 ms apart, which is slower than `fast_ms`,
so the base cap of 1000 ms paces delivery and no 5 s cap fires.

## Real recording (beacon-live-2026-10-12, 57 frames, 50x50)

`python3 mock/mock_harness.py entrants/decide/adaptive --frames mock/beacon-live-2026-10-12.frames.ndjson --oracle mock/beacon-live-2026-10-12.oracle.ndjson`

| Recording | Violations | Det. | Deliveries (settled) | Peak/s | Deferred | Without pending | Missed | Latency p50 / p95 / max ms | False settles | Idle viol. | Resp. p50 / max ms |
|---|---|---|---|---|---|---|---|---|---|---|---|
| beacon-live | 0 | yes | 4 (4) | 2 | 0 | 0 | 0/4 | 211.4 / 251.4 / 251.4 | 0 | 0 | 0.02 / 0.57 |

All four deliveries were `quiet 200 ms`, at 1.42 s, 1.95 s, 2.43 s and 3.39 s. The recording's frames
are about 80 ms apart, with one 40 ms and one 62 ms gap, so the windows doubled only on the frame that
ended the flash.

## Extra checks run (not part of the deliverable)

- Parameter extremes over all built-in scenarios gave 0 violations and were deterministic:
  `fast_ms=1000`; `quiet_ms=5000 cap_ms=5000`; `quiet_ms=0 cap_ms=10`;
  `fast_ms=1000 quiet_ms=5000 cap_ms=5000`. Every 5000 ms cap delivered at 4500 ms. `quiet_ms=0`
  peaked at 5/s with no deferrals.
- A synthetic burst file in `/tmp` (not kept) tested the doubling path:
  - 300 frames 10 ms apart, each with a significant change, followed by frames 20 ms apart carrying
    only noise.
  - During the first burst the windows hit the 4.5 s ceiling. The first delivery was `cap 1000 ms`,
    unsettled, at 3050 ms, 50 ms after the burst ended.
  - After the change the 20 ms frames kept the quiet window doubled. The settled delivery came 50 ms
    after they stopped plus the base quiet window.
  - 0 violations, deterministic.

## Assumptions

- **Cap ceiling.** The effective cap is never more than 4500 ms, including `cap_ms` set above 4500.
  The harness forces a 5 s cap with a violation, the mock checks `>= 5 s`, and live mode adds latency.
  The stricter reading keeps a margin.
- **Doubling rule.** "Keep doubling while they do" is read as one doubling per consecutive fast
  interval. With the defaults, a 10 ms burst reaches the ceiling within a few frames. Return to base is
  immediate once a gap of at least `fast_ms` is seen, either as the current gap since the newest frame
  or as an interval inside `recent_frames_t`.
- **Frames counted.** `recent_frames_t` counts all frames, including ones whose changes were all
  suppressed. The packet says to judge from `recent_frames_t`.
- **Quiet start.** The quiet window is measured from `pending.last_t`, the latest significant change.
- **Animations.** Under the "as quiet" method a delivery is due on significant change. Spec §6.3 allows
  a delivery on `animations_changed` but does not require one. The entrant uses it only when an
  animation left the list, which can mean a frozen or stopped animation and is worth reading. An
  animation appearing at the start of a watch would otherwise cause an empty delivery during idle time.
- **Floor.** When a delivery is due before the floor, the entrant answers `hold` with `wake_t` at the
  floor (spec §6.3 permits this) rather than `deliver`.
- **Bad input.** A request with an unknown `type`, or invalid JSON, gets a one-line `error` response.
  Parameters outside their declared range are clamped.

## Mock discrepancies

None affect this entrant. The mock's comments and its `keyframe_budget_bytes` note cite spec v3, but
its `decide` behaviour (rate floor, reset handling, wake-cancelled-by-frame, the 5 s cap) matches spec
v4 as far as this entrant exercises it.

## With real recordings

- Sweep `fast_ms` against the real burst cadence (10 to 40 ms) to check that the doubling separates
  redraw bursts from steady 80 ms animation.
- Consider doubling per elapsed `fast_ms` of sustained fast frames instead of per frame, so that a
  sustained firehose is not held to the 4.5 s ceiling as quickly.
- Check whether stopped-animation deliveries carry useful content or only noise from `separate`
  flicker. If they are noise, also require that the stopped animation stays gone for one quiet window.
