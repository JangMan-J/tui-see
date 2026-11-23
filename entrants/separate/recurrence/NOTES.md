# recurrence — separate / protocol 2

## Method

Each cell's state is its grapheme plus resolved foreground, background, bold, dim, and underline values. The entrant compares every frame against its own previous states, recording actual transitions independently of the detector's rectangles. A rolling per-cell deque and state counter remember departed states and transition times. A requested changed cell is suppressed only if its new state previously occupied that cell within the window and the transition count, including the current change, is at least `n`; everything else in the input change union is significant. Expired histories are removed on every frame. Suppressed cells are merged into horizontal runs and vertically adjacent equal-width spans, without covering holes, and reported as animations. No text, program, position, or fixture has special treatment.

## Build and run

Python 3 standard library, matching the mock's runtime; no build or installation required.
The manifest runs `python3 -B entrant.py` with this directory as cwd. The process reads stdin and writes exactly one compact JSON line to stdout for each request. It performs no explicit filesystem I/O, networking, subprocess execution, or clock reads. `-B` prevents bytecode writes. All decisions use request frame timestamps; no randomness is used.

From the project root:

```sh
export PYTHONDONTWRITEBYTECODE=1
python3 mock/mock_harness.py entrants/separate/recurrence --json entrants/separate/recurrence/report.json
python3 mock/mock_harness.py entrants/separate/recurrence --frames mock/beacon-live-2026-10-12.frames.ndjson --oracle mock/beacon-live-2026-10-12.oracle.ndjson --json entrants/separate/recurrence/report-live.json
```

The extra `--json` on the real-recording command preserves its complete result. Both commands exited 0; every scenario printed `violations=0  deterministic`. Defaults are `n=3`, `window_ms=2000`.

## Built-in mock results

Rates and counts are cell-change observations, not unique screen coordinates. N/A means no noise observations. Timings are the mock's measured response milliseconds, rounded here; the JSON preserves full precision.

| Scenario | Frames | Violations | Deterministic | Noise suppressed / total (rate) | Significant kept / total (rate) | Significant suppressed | Suppressed rectangles (label `recurrence`) | Response p50 / max ms |
|---|---:|---:|---|---|---|---:|---:|---|
| beacon | 61 | 0 | yes | 49/56 (0.8750) | 25/25 (1.0000) | 0 | 49 | 0.305 / 10.723 |
| idle | 21 | 0 | yes | 0/22 (0.0000) | 7/7 (1.0000) | 0 | 0 | 0.048 / 17.418 |
| spinner-ends | 28 | 0 | yes | 17/24 (0.7083) | 1/1 (1.0000) | 0 | 17 | 0.094 / 20.905 |
| multi-phase | 7 | 0 | yes | 0/0 (N/A) | 104/125 (0.8320) | 21 | 5 | 0.273 / 13.496 |
| progress | 52 | 0 | yes | 0/0 (N/A) | 41/87 (0.4713) | 46 | 46 | 0.083 / 12.841 |
| scroll-log | 21 | 0 | yes | 0/0 (N/A) | 234/266 (0.8797) | 32 | 7 | 0.304 / 22.852 |

## Real-recording mock results

Input: `mock/beacon-live-2026-10-12.frames.ndjson` with `mock/beacon-live-2026-10-12.oracle.ndjson`. Its scenario name is also `beacon`.

| Scenario | Frames | Violations | Deterministic | Noise suppressed / total (rate) | Significant kept / total (rate) | Significant suppressed | Suppressed rectangles (label `recurrence`) | Response p50 / max ms |
|---|---:|---:|---|---|---|---:|---:|---|
| beacon-live-2026-10-12 | 57 | 0 | yes | 52/55 (0.9455) | 25/25 (1.0000) | 0 | 52 | 0.622 / 12.850 |

### Final animations and ground truth

Each animation below is `(rect; rate_hz; since_t in ns)`. Animation metadata uses only request timestamps.

| Scenario | Final animations | Ground-truth final noise rects |
|---|---|---|
| beacon | `([1,14,1,14]; 12.5; 2560000000)` | `[1,14,1,14]` |
| idle | none | `[2,8,2,12]` |
| spinner-ends | none | none |
| multi-phase | `([2,2,3,6]; 1.5; 700000000)`, `([2,8,2,12]; 1.5; 700000000)`, `([2,14,2,17]; 1.5; 700000000)`, `([3,9,3,9]; 1.5; 700000000)`, `([3,13,3,13]; 1.5; 700000000)` | none |
| progress | none | none |
| scroll-log | `([2,2,7,2]; 5.0; 2200000000)`, `([7,11,7,11]; 5.0; 2200000000)` | none |
| beacon-live-2026-10-12 | `([1,14,1,14]; 12.5; 2707112089)` | `[1,14,1,14]` |

### Every significant cell suppressed

All coordinates are zero-based, ranges inclusive. Exact individual records are also in `report.json` under each result's `significant_missed`; none of these lists reached the mock's 50-record truncation limit. The live recording, built-in beacon, idle, and spinner-ends had no significant cells suppressed.

- **multi-phase: 21 observations**, all at `t=2200000000`, `seq=6`: row 2, columns 2–6 (`Name:`), 8–12 (`file-`), 14–17 (`.txt`); row 3, columns 2–6 (`Size:`), column 9 (`0`), column 13 (`B`).
- **progress: 46 observations**, all at cell `[2,25]`: every sequence `k=5..50` at `t=k*100000000` ns. The new character is the single digit `str((2*k) % 10)`, i.e. `0,2,4,6,8` repeatedly through sequence 49, then `0` at sequence 50. These are recurrent digits within otherwise advancing progress values; the assigned per-cell method cannot infer their broader meaning.
- **scroll-log: 32 observations**:

| t (ns) | seq | Cells suppressed and new text |
|---:|---:|---|
| 3000000000 | 15 | `[2,10]` = `1` |
| 3200000000 | 16 | column 2, rows 2–7 = `1`, `2`, `3`, `4`, `5`, `6` respectively |
| 3400000000 | 17 | column 2, rows 2–7 = `2`, `3`, `4`, `5`, `6`, `7` respectively |
| 3600000000 | 18 | column 2, rows 2–7 = `3`, `4`, `5`, `6`, `7`, `8` respectively |
| 3800000000 | 19 | column 2, rows 2–7 = `4`, `5`, `6`, `7`, `8`, `9` respectively |
| 4000000000 | 20 | column 2, rows 2–7 = `5`, `6`, `7`, `8`, `9`, `0` respectively; also `[7,11]` = `0` |

These misses are scoring losses, not protocol violations, and were not patched using fixture knowledge. The 5 s delivery cap belongs to `decide`, not this slot; the separate mock's progress run passes its applicable checks.

## Assumptions

- The rolling transition window is `(t - window_ms*1000000, t]`: events exactly at its lower bound expire. This conservatively avoids suppressing on boundary-only evidence.
- “Already showed” means a state occupied the cell during some part of that window before the current transition, not merely that its entry timestamp is within the window. Histories therefore retain the time a state was departed. A prime state can qualify for a later return, but prime itself is not a transition.
- The current actual transition counts toward `n`, but its new state is tested against prior history before insertion. No-op detector cells stay significant and do not inflate transition counts. Overlapping input rectangles are deduplicated. Actual transitions outside the input change union update history but never appear in classification output.
- Equality includes the five documented style fields and the exact grapheme, including blanks and wide-character continuation strings. Frame-local style index changes alone do not count. Unknown request fields and unknown style fields are ignored.
- `reset` of any reason clears all history; `prime` establishes a fresh reference without counting changes.
- Animations describe only cells suppressed on this request, not extrapolated unchanged motion. A stopped or newly significant cell therefore disappears immediately. For a merged rectangle, `rate_hz` is the arithmetic mean of its cells' change counts divided by the full configured window in seconds, and `since_t` is the oldest included change across its cells. This preserves exact geometry while defining metadata for cells with different histories.

## Timing and limitations

The reported p50 response times (0.048–0.622 ms across these runs) are below both the approximately 80 ms animated render interval and 10 ms burst interval. The mock's timing list includes hello/startup, reset, and prime as well as separate calls; its maxima therefore cannot be interpreted as steady-state frame latency. Its `response_ms` values are elapsed pipe-response measurements, not process CPU time. All calls passed its 2000 ms call bound. The implementation scans the current grid and active histories each frame; retained transition history is window-limited, rather than lifetime-limited. No GPU or model is used. The mock does not prove the 4 GiB bound under arbitrary adversarial grid sizes and transition rates.

## Mock discrepancies

No behavioral conflict affecting this entrant was observed between the protocol-2 mock and spec v4. Validation/reporting limitations: the mock's separate validator checks partition and geometry but not animation rate/since types; it checks significant and animation rectangle bounds directly, while suppressed geometry is principally constrained by the partition check. Its timing metric is elapsed response latency despite the internal name `cpu`. These limitations did not change the implementation. No mock, packet, specification, or other entrant files were modified.

## What I would change with more real recordings

The supplied real recording passes without significant misses. With more varied recordings, sweep only the existing `n` and `window_ms` parameters and compare suppression against significant retention, especially repeated redraws, scrolling, and numeric updates. Shorter windows or larger thresholds may preserve more meaningful recurrences at the cost of passing more animation. No parameter was tuned against this recording. Context-aware suppression could address the cell-level ambiguity but would change the assigned method, so it is not included.
