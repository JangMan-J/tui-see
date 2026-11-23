# separate / periodicity

## Method
The entrant keeps, for every cell it has seen change, the last `min_changes + 1` change times (taken from the
frame `t` of the request) and the set of states (grapheme + resolved style) the cell has shown. A cell is
**periodic** when its last `min_changes` change intervals are each within `tolerance` of their mean (relative to
the mean, mean > 0). A change on a periodic cell is suppressed (label `periodic`); every other changed cell is
significant. The suppressed cells whose latest change was suppressed and that changed within the last 3 mean
intervals are reported as `animations` (row runs of adjacent cells, identical column spans merged vertically),
with `rate_hz` = mean of 1e9 / mean interval over the cells and `since_t` = start of the regular stretch (the
oldest change time in the window when the cell became regular, kept while it stays regular).
Cell changes are taken from the entrant's own comparison of the frame with the previous one (it requests
`cells`), not from the request's `changes` alone: a cell listed in `changes` whose state did not actually differ
is no timing event (suppressed only if it is currently an active animation, otherwise significant). This
keeps the null `detect` (whole grid "changed" every frame) from making every cell look periodic.
`reset` clears all state; the following `prime` sets the reference grid.

## Never-seen state (spinner replaced by a tick)
A periodic cell that changes to a state it never showed is **significant**, but only once its vocabulary is
established: the cell must already have revisited a state (shown a state it had shown before, the prime
state included). Before that, new states are treated as part of the cycle, so a counter (a clock digit going
0..9) is not "new state every second". The novel change is not counted as an animation; its time still counts
as a change time, so a following regular change is suppressed again. Spinner → `✓` is therefore significant
(spinner-ends: 1/1 significant kept).

## Build and run
No build. `python3 periodicity.py` (stdlib only, Python 3). `entrant.json` runs it with this directory as cwd.
Per-request time: p50 0.14–0.36 ms, max 14–27 ms (first call, interpreter warm-up) on the mock scenarios, 50x50 grid p50 0.58 ms.

## Mock results (default parameters min_changes=4, tolerance=0.25)
Command: `python3 mock/mock_harness.py entrants/separate/periodicity --json entrants/separate/periodicity/report.json`

| Scenario | Violations | Deterministic | Noise suppressed | Significant kept | Significant suppressed |
|---|---|---|---|---|---|
| beacon | 0 | yes | 52/56 (0.9286) | 25/25 (1.0) | 0 |
| idle | 0 | yes | 16/22 (0.7273) | 7/7 (1.0) | 0 |
| spinner-ends | 0 | yes | 20/24 (0.8333) | 1/1 (1.0) | 0 |
| multi-phase | 0 | yes | 0/0 (n/a) | 125/125 (1.0) | 0 |
| progress | 0 | yes | 0/0 (n/a) | 35/87 (0.4023) | 52 |
| scroll-log | 0 | yes | 0/0 (n/a) | 162/266 (0.609) | 104 |

Real recording: `python3 mock/mock_harness.py entrants/separate/periodicity --frames mock/beacon-live-2026-10-12.frames.ndjson --oracle mock/beacon-live-2026-10-12.oracle.ndjson`

| Scenario | Violations | Deterministic | Noise suppressed | Significant kept | Significant suppressed |
|---|---|---|---|---|---|
| beacon (live, 50x50, 57 frames) | 0 | yes | 47/55 (0.8545) | 25/25 (1.0) | 0 |

## Significant cells suppressed (misses)
- **progress**: 52 cells. The percentage digits at c24–c25 of row 2 change every 100 ms, so they look periodic.
  Their values are information (progress). The bar cells change once each and are kept.
- **scroll-log**: 104 cells. Once the window scrolls, text cells in columns 2, 10, 11 (line number, step number)
  change every 200 ms and are suppressed. The new line text in those columns is lost.
- Real recording and the other four scenarios: none.

A pure timing test cannot tell a counter or a scrolling log from an animation. These misses are the method's
cost, not a bug. The suppression only starts after `min_changes + 1` changes, so the first 4 changes of every
animation are passed as significant (the noise-passed counts above).

## Real-recording observation
The spinner is clean at 80 ms except once: frames 19→20 are 40 ms apart (the `K7Q2` flash frame, which does not
move the spinner) and 20→21 are 80 ms, so the spinner's change interval was 120 ms. No frame was dropped; the
fixture slept 40 ms inside its loop before the next tick (frame `t`: 1705, 1746, 1826 ms). A program-caused beat
skip like this is ordinary in real TUIs. With `min_changes=4` and `tolerance=0.25` one 120 ms interval among four
80 ms gives deviation 33 % of the mean, so regularity is lost and 4 more spinner changes pass before the cell is
re-suppressed (8 noise cells passed instead of 4). (Corrected after the project owner's review; the first draft
blamed the source.)

## Assumptions
- A change event needs the entrant's own comparison to differ (see Method). The `changes` list only decides which
  cells are classified.
- A cell in `changes` that is identical in the entrant's view is significant unless currently an active animation.
- "Start of the regular stretch" = oldest change in the current window of `min_changes + 1` times.
- Spec §6.2 says `animations` may cover unchanged cells; the entrant reports each periodic cell for 3 mean
  intervals after its last change, then drops it.

## Mock discrepancies
None found for the `separate` slot.

## With real recordings I would change
- Tolerate a skipped beat: accept an interval of about k × the base interval (k = 2, 3), so one program-caused
  beat skip does not cost `min_changes` extra changes.
- Require the state sequence to cycle (not only the timing) before suppressing, to keep counters and scrolling
  logs significant; this needs more changes of history than 4 to be reliable.
- Replay a slow animation (≥ 1 s period) over real pane noise to set `tolerance` from the actual frame-time jitter.
