# quiet — decide entrant, protocol 2

## Method

Wait until `pending.last_t + quiet_ms` without another significant change, then deliver with `settled: true`. When enabled, `cap_ms` bounds the wait from `pending.first_t` and produces an unsettled delivery with a cap reason. Independently, a mandatory safety deadline delivers strictly before pending changes reach the protocol's 5 s limit. Recompute the earliest deadline on every frame or wake, respecting the delivery floor; no deliverable cells, transients, or changed animation metadata means hold without a wake. The implementation uses request timestamps and metadata only, requests no frame fields, works for both source kinds, and never reads screen content, clocks, files, or randomness for decisions. It performs no filesystem writes, network access, or subprocess creation. State consists only of parameters and the delivery-floor duration.

## Build and run

Python 3 standard library, matching the mock's runtime; no build or installation needed.
The manifest runs `python3 -I -B entrant.py` from this directory. `-I` isolates Python's environment/import path and `-B` prevents bytecode writes. Send one JSON request per line on stdin; each response is flushed immediately; EOF exits.

Run from the project root (the environment variable prevents the **mock** from writing bytecode outside this entrant):

```sh
PYTHONDONTWRITEBYTECODE=1 python3 mock/mock_harness.py entrants/decide/quiet --json entrants/decide/quiet/report.json
PYTHONDONTWRITEBYTECODE=1 python3 mock/mock_harness.py entrants/decide/quiet --param quiet_ms=200 --param cap_ms=1000 --json entrants/decide/quiet/report-200-1000.json
PYTHONDONTWRITEBYTECODE=1 python3 mock/mock_harness.py entrants/decide/quiet --frames mock/beacon-live-2026-10-12.frames.ndjson --oracle mock/beacon-live-2026-10-12.oracle.ndjson --json entrants/decide/quiet/report-live.json
```

All three commands exited successfully. Every scenario printed `violations=0  deterministic`.

## Results

Latency and response times are milliseconds. `Empty` means the mock's `deliveries_without_pending` (an animation-list change still authorizes delivery). `Idle` is the scored idle-delivery count, not a protocol violation. Response p50/max is the mock's measured request-response wall time, including lifecycle requests/startup and pipe/scheduling overhead, **not** entrant-only CPU time. All rows have zero pending cells and zero pending transients at the end. The reports retain exact timings, delivery details, and per-event latency; tables round response timings only.

### Defaults: quiet_ms=250, cap_ms=0

| Scenario | Frames | Violations | Deterministic | Deliveries | Settled | Peak/s | Deferred | Empty | Scripted | Missed | Latency p50/p95/max | False settles | Idle | Response p50/max |
|---|---:|---:|:---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---|
| beacon | 61 | 0 | yes | 5 | 5 | 2 | 0 | 1 | 4 | 0 | 250/290/290 | 0 | 0 | 0.0356/11.1754 |
| idle | 21 | 0 | yes | 2 | 2 | 1 | 0 | 1 | 1 | 0 | 250/250/250 | 0 | 1 | 0.0471/13.6364 |
| spinner-ends | 28 | 0 | yes | 2 | 2 | 1 | 0 | 1 | 1 | 0 | 250/250/250 | 0 | 0 | 0.0156/10.5866 |
| multi-phase | 7 | 0 | yes | 2 | 2 | 1 | 0 | 0 | 2 | 0 | 250/250/250 | 0 | 0 | 0.0167/11.3569 |
| progress | 52 | 0 | yes | 2 | 1 | 2 | 0 | 0 | 51 | 0 | 2499.999999/4799.999999/4999.999999 | 0 | 0 | 0.0229/14.7747 |
| scroll-log | 21 | 0 | yes | 1 | 1 | 1 | 0 | 0 | 20 | 0 | 2250/3850/4050 | 0 | 0 | 0.0680/19.4618 |

The first progress delivery is unsettled at `t=5099999999`, exactly 1 ns before the mandatory deadline for `first_t=100000000`; its reason is `protocol cap 5000 ms`.

### Alternate: quiet_ms=200, cap_ms=1000

| Scenario | Frames | Violations | Deterministic | Deliveries | Settled | Peak/s | Deferred | Empty | Scripted | Missed | Latency p50/p95/max | False settles | Idle | Response p50/max |
|---|---:|---:|:---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---|
| beacon | 61 | 0 | yes | 5 | 5 | 2 | 0 | 1 | 4 | 0 | 200/240/240 | 0 | 0 | 0.0130/16.4208 |
| idle | 21 | 0 | yes | 2 | 2 | 1 | 0 | 1 | 1 | 0 | 200/200/200 | 0 | 1 | 0.0734/15.8792 |
| spinner-ends | 28 | 0 | yes | 2 | 2 | 1 | 0 | 1 | 1 | 0 | 200/200/200 | 0 | 0 | 0.0903/20.7441 |
| multi-phase | 7 | 0 | yes | 2 | 2 | 1 | 0 | 0 | 2 | 0 | 200/200/200 | 0 | 0 | 0.1068/16.5735 |
| progress | 52 | 0 | yes | 5 | 1 | 2 | 0 | 0 | 51 | 0 | 500/1000/1000 | 0 | 0 | 0.0340/11.5613 |
| scroll-log | 21 | 0 | yes | 4 | 1 | 2 | 0 | 0 | 20 | 0 | 400/1000/1000 | 0 | 0 | 0.0545/26.4187 |

### Live recording, default parameters

Input: `mock/beacon-live-2026-10-12.frames.ndjson` and its supplied oracle. The mock calls this recording `beacon`.

| Scenario | Frames | Violations | Deterministic | Deliveries | Settled | Peak/s | Deferred | Empty | Scripted | Missed | Latency p50/p95/max | False settles | Idle | Response p50/max |
|---|---:|---:|:---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---|
| beacon (live recording) | 57 | 0 | yes | 5 | 5 | 2 | 0 | 1 | 4 | 0 | 261.426011/301.409523/301.409523 | 0 | 0 | 0.1568/10.3446 |

These are replay results against a real recording, not an end-to-end live watch test. The decide mock scores delivery timing rather than compose/rank text coverage, bytes, or tokens.

## Assumptions

- `cap_ms=0` disables only the optional cap. The canonical 5 s requirement always applies, including transient-only pending changes. Interpret it strictly: deliver at `first_t + 5_000_000_000 - 1` ns if necessary. The same mandatory limit takes precedence when `cap_ms=5000` or `quiet_ms=5000`.
- With `pending.last_t=null` and changed animation metadata, use `baseline_t` as the start of the no-significant-change interval. Animation motion does not restart that interval. This permits a metadata-only delivery and explains the single idle-delivery score in both idle runs; it is not a protocol violation.
- If cap and quiet conditions are both satisfied, the cap takes precedence and the delivery is unsettled. This conservatively avoids claiming quiet at a cap-triggered delivery.
- Hold until `max(baseline_t + min_delivery_ms, earliest_deadline)` instead of asking for a deferred delivery. Empty pending data without an animation change never authorizes a delivery. Resets and primes need no local pending-state cleanup because each decide request supplies the authoritative baseline and pending timestamps.

## Mock discrepancies

The mock's cap check uses `age >= 5 s` before calling decide at an intermediate wake or frame (`mock/mock_harness.py`, `_cap_check` and its callers). Thus a wake exactly at the deadline can be penalized before its answer. The spec does not explicitly order those operations at equality; the strict-before interpretation above satisfies the stricter reading rather than relying on equality. No mock, packet, or spec changes were made.

The mock labels its timing accumulator `cpu`, but `_request` measures elapsed `perf_counter` time around waiting for a response. The tables therefore describe response wall time, not the CPU-time metric promised for the real scorer.

## What to change with more real recordings

Keep the content-neutral method unchanged and sweep only the assigned quiet/cap parameters across varied redraw bursts, scrolling, and prolonged progress. The supplied recording passes at defaults; it is insufficient to retune defaults. The 200/1000 run demonstrates the expected latency/delivery-count trade-off on continuous change. More recordings should establish which quiet window avoids false settles and which optional cap keeps ongoing work readable. Actual live scheduler delays near the hard cap also need measurement; the 1 ns strict-boundary margin is virtual-clock-safe but is not a claim about operating-system wake precision.
