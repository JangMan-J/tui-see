# decide / interval

## Method

This standard-library Python entrant requests delivery when cells, transients, or an animation-list change are pending and `t >= baseline_t + ms * 1_000_000`. Before that deadline it arms a wake at the deadline; without deliverable work it holds without a wake. It marks a delivery settled only when the latest frame timestamp is later than the latest significant-change timestamp (or there have been no significant changes). A wake does not itself establish settlement. The reason is `interval <ms> ms`. The harness owns the baseline, pending history, and delivery-rate floor. The entrant uses integer request timestamps only, reads no screen content or files, writes no files, starts no processes, and uses neither randomness nor a clock.

## Build and run

No build or dependencies beyond Python 3. The manifest runs `python3 -I -B entrant.py` from this directory. Isolated Python mode ignores Python environment configuration; `-B` disables bytecode writes. Supply protocol-2 JSON lines on stdin; responses are flushed one line at a time. EOF exits normally.

From the project root, run the two acceptance commands below. Set `PYTHONDONTWRITEBYTECODE=1` for the harness to avoid generating bytecode in `mock/` (as done during validation).

```sh
export PYTHONDONTWRITEBYTECODE=1
python3 mock/mock_harness.py entrants/decide/interval --json entrants/decide/interval/report.json
python3 mock/mock_harness.py entrants/decide/interval --frames mock/beacon-live-2026-10-12.frames.ndjson --oracle mock/beacon-live-2026-10-12.oracle.ndjson
```

## Built-in mock results

Defaults: `ms=200`. Every scenario printed `violations=0  deterministic`; command exit status was 0. Full built-in results, delivery details, event latencies, and response timings are in `report.json`.

| Scenario | Frames | Violations | Deterministic | Deliveries | Peak/s | Deferred | Settled | Without pending | Scripted | Missed | Latency p50/p95/max (ms) | False settles | Idle violations |
|---|---:|---:|:---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|
| beacon | 61 | 0 | yes | 6 | 3 | 0 | 2 | 1 | 4 | 0 | 0 / 0 / 0 | 0 | 0 |
| idle | 21 | 0 | yes | 2 | 1 | 0 | 1 | 1 | 1 | 0 | 0 / 0 / 0 | 0 | 1 |
| spinner-ends | 28 | 0 | yes | 2 | 1 | 0 | 1 | 1 | 1 | 0 | 0 / 0 / 0 | 0 | 0 |
| multi-phase | 7 | 0 | yes | 4 | 2 | 0 | 0 | 0 | 2 | 0 | 0 / 0 / 0 | 0 | 0 |
| progress | 52 | 0 | yes | 26 | 5 | 0 | 0 | 0 | 51 | 0 | 100 / 100 / 100 | 0 | 0 |
| scroll-log | 21 | 0 | yes | 20 | 5 | 0 | 0 | 0 | 20 | 0 | 0 / 0 / 0 | 0 | 0 |

All six runs ended with zero pending cells and zero pending transients. `idle_violations=1` is a score, not a protocol violation: the initial animation-list announcement is a permitted delivery during the scripted idle period. Animation-only deliveries explain the `without_pending` counts.

### Measured response time

These are the mock's measured request/response elapsed times, rounded to three decimals; maxima include startup/hello. They are not isolated CPU measurements and do not affect decisions.

| Scenario | Response p50 (ms) | Response max (ms) |
|---|---:|---:|
| beacon | 0.137 | 10.791 |
| idle | 0.117 | 15.412 |
| spinner-ends | 0.131 | 13.385 |
| multi-phase | 0.159 | 22.069 |
| progress | 0.017 | 19.118 |
| scroll-log | 0.067 | 18.242 |

## Real recording mock results

Input: `mock/beacon-live-2026-10-12.frames.ndjson` and its supplied oracle. The mock labels this recording `beacon`. Default parameters, exit status 0:

| Recording | Frames | Violations | Deterministic | Deliveries | Peak/s | Deferred | Settled | Without pending | Scripted | Missed | Latency p50/p95/max (ms) | False settles | Idle violations |
|---|---:|---:|:---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|
| beacon-live-2026-10-12 | 57 | 0 | yes | 6 | 3 | 0 | 2 | 1 | 4 | 0 | 11.380040 / 11.426011 / 11.426011 | 0 | 0 |

The printed summary was:

```text
decide=interval on beacon (57 frames): violations=0  deterministic
  deliveries=6 (peak 3/s, 0 deferred) settled=2 without_pending=1  scripted=4 missed=0  latency_ms p50=11.38004 p95=11.426011 max=11.426011  false_settles=0 idle_violations=0
```

## Additional validation

- All six built-ins also passed with `ms=10` and `ms=5000`, with zero violations and deterministic replay. At 10 ms, harness floor deferrals occurred as permitted; at 5000 ms, continuous progress did not trigger the cap.
- A direct subprocess session checked 14 responses: lifecycle acknowledgments, deadline wake, changed-frame wake remaining unsettled, unchanged latest frame being settled, transient-only and animation-only delivery, empty hold, resize/reprime scheduling, unknown-field tolerance, and closed reset. Two runs were byte-identical, produced one response per request, exited at EOF within two seconds, and emitted no stderr.

## Assumptions

- “While something is pending” includes every delivery-eligible case in spec section 6.3, including animation-list changes. `pending.touched` alone does not authorize delivery. With no eligible work, `wake_t` is null rather than repeatedly waking after an expired interval.
- The latest frame, not the wake time, determines settlement. Equal latest frame/change timestamps conservatively mean unsettled; timestamps cannot distinguish multiple frames received at the same instant. Missing frame history also means unsettled.
- “Delivery is allowed” means the section 6.3 eligibility condition. When `ms` is below the rate floor, the entrant follows the method's exact interval and allows the harness to defer the response rather than substituting a different wake deadline.
- Resets need no local timing state: each subsequent request supplies its new baseline and histories. The parameter survives resets.
- The interval is never extended by ongoing changes. With the specified maximum of 5000 ms and normal ordering `first_t >= baseline_t`, its deadline is no later than the pending-change cap deadline.

## Mock discrepancies

No discrepancy required changing the method in either acceptance run. The mock calls its response timing accumulator `cpu`, but measures elapsed `perf_counter()` time around pipe responses; the table above labels that measurement accordingly. Its decide scorer measures event-to-first-subsequent-delivery latency, not composed-item coverage, and does not report bytes/tokens, image costs, or separate restyle/transient coverage. The results establish the mock's checks, not validation of unimplemented downstream slots.

## With more real recordings

The supplied recording passes without method changes. With additional recordings, sweep only the prescribed `ms` parameter to compare delivery volume against event latency, and check whether unchanged re-renders make settlement claims premature during multi-stage redraws. Retain the fixed-interval rule and content neutrality; do not add fixture-specific heuristics. Actual live-source queuing and end-to-end composition coverage remain outside these mock runs.
