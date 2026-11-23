# separate / looping

## Method

Each frame's changed cells (from the request's `changes`) are grouped into regions: cells that touch
(8-adjacency) or sit in the same word. A region's change set is the exact (position, grapheme, style)
content of its changed cells and of the words that contain them. The region's key is that change set
paired with the change sets its cells last belonged to. When the same key was produced by an earlier
frame within `window_ms`, the frame difference is looping: the region's cells are suppressed with
label `looping` and join the animation list. Every other changed cell is significant. The first time
a loop goes round, its cells stay significant. Suppression starts once a transition between two
change sets comes back. One significant change takes a cell off the animation list. A cell also
leaves the list when `window_ms` passes without another suppression.

## Definitions

These were fixed before the implementation, and `looping.py` implements them as written.

- **State** of a cell in a frame: the pair (grapheme, style). Style is the cell's `style_table` entry
  with all its fields, compared as canonical JSON. `fg`/`bg` are already resolved colours.
- **Word**: a maximal run of cells on one row whose grapheme is not `" "`. The `""` cell to the right
  of a wide character counts as non-blank, so a wide character stays inside its word. A blank cell
  that changed is a one-cell word of its own.
- **Changed cells** of a frame: the union of the request's `changes` rects.
- **Region**: a connected group of changed cells. Two changed cells are connected when they are
  8-adjacent (they share an edge or a corner) or when they lie in the same word of the current frame.
- **Extent** of a region: its changed cells plus every cell of every word that contains one of them.
- **Change set** of a region: the set of (row, col, state) triples over the region's extent, with
  states taken from the current frame. A frame produces one change set per region.
- **Predecessor** of a region: the set of change sets that its changed cells last belonged to. A cell
  with no earlier change since the last `reset` contributes "none".
- **Key** of a region: the pair (predecessor, change set).
- **Repeats**: a region repeats when some earlier frame `t'` produced an identical key (equal as sets,
  positions included), with `t - t' <= window_ms` and no `reset` in between.
- **Classification**: every changed cell of a repeating region is suppressed with label `looping`.
  Every other changed cell is significant.
- **Animations**: a cell joins the looping set when it is suppressed. It leaves the set when it gets a
  significant change, or when `window_ms` has passed since its last suppression. `animations` lists
  the looping set as per-row runs. For each run, `since_t` is the earliest time any of its cells
  joined the set. `rate_hz` is (n − 1) / span over the distinct change times of the run's cells in
  the last `window_ms`, rounded to 3 decimals. It is `null` when there are fewer than two such times.

### Why words and predecessors are part of the key

- **Words.** With bare (cell, new state) pairs, a counter's units digit looks like a spinner, because
  that one cell really does cycle (`…8%`, `…18%`, `…28%` every 500 ms). With the containing word in
  the extent, the change sets become `8%` vs `18%`, which never repeat. A spinner surrounded by
  blanks keeps a one-cell extent and still repeats. Ablation: with words removed (predecessors kept),
  `progress` suppressed 27 of its 87 significant cells.
- **Predecessors.** If the key were the change set alone, `A → blank → A` would count as a loop.
  multi-phase does exactly this when it redraws the `Name:`/`Size:` labels 1.5 s after it cleared
  them. With the change set alone, that run suppressed 10 significant cells (115/125 kept). With the
  predecessor in the key, the transition (blank → A) is new, and all 125 are kept. The price is one
  more tick before a spinner is recognised.

## Build and run

There is no build step. The entrant uses only the Python 3 standard library. `command` is
`["python3", "looping.py"]`, run from this directory. To check it:

```sh
python3 mock/mock_harness.py entrants/separate/looping --json entrants/separate/looping/report.json
python3 mock/mock_harness.py entrants/separate/looping \
  --frames mock/beacon-live-2026-10-12.frames.ndjson --oracle mock/beacon-live-2026-10-12.oracle.ndjson
```

## Mock results (default `window_ms=2000`)

Built-in scenarios (`report.json`):

| Scenario | Violations | Deterministic | Noise suppressed | Significant kept | Significant cells suppressed | Final animations |
|---|---|---|---|---|---|---|
| beacon | 0 | yes | 47/56 (0.8393) | 25/25 (1.0) | none | `[1,14,1,14]` 12.5 Hz |
| idle | 0 | yes | 0/22 (0.0) | 7/7 (1.0) | none | none |
| spinner-ends | 0 | yes | 15/24 (0.625) | 1/1 (1.0) | none | none (the `✓` cleared it) |
| multi-phase | 0 | yes | n/a (0/0) | 125/125 (1.0) | none | none |
| progress | 0 | yes | n/a (0/0) | 87/87 (1.0) | none | none |
| scroll-log | 0 | yes | n/a (0/0) | 266/266 (1.0) | none | none |

Real recording `mock/beacon-live-2026-10-12` (57 frames, 50×50, Zellij 0.45.1):

| Recording | Violations | Deterministic | Noise suppressed | Significant kept | Significant cells suppressed | Final animations |
|---|---|---|---|---|---|---|
| beacon-live | 0 | yes | 50/55 (0.9091) | 25/25 (1.0) | none | `[1,14,1,14]` 12.482 Hz, since 0.664 s |

The noise that passed is the first cycle of each spinner plus one tick: 8 + 1 ticks for the 8-glyph
synthetic spinner, and 4 + 1 for the 4-glyph live one. idle's 1 Hz clock is reported as noise by the
oracle, but it never repeats a change set within 2 s, so by this method's own rule it is not looping.
No window catches it, because its word (`00:01`, `00:02`, …) never repeats.

### Response time

These are the harness's `response_ms` figures. Each max includes `hello`, which is Python start-up
(12–23 ms).

- **Per `separate` call, mock scenarios:** p50 is 0.09–0.33 ms, and the live recording is under 0.5 ms.
- **Stress test** (my own driver, timed end to end over the pipe including JSON, with every cell
  changing every frame): 24×80 p50 3.4 ms, max 5.0 ms; 50×50 p50 4.3 ms, max 5.9 ms; 60×200 p50
  21 ms, max 25 ms.

Only a full-screen change on a very large pane comes near the 10 ms burst cadence. Typical frames
are well under 1 ms.

## Assumptions

- **Reset.** All history is cleared on every `reset`, whatever its `reason`: change sets, predecessors,
  and the looping set. This is the stricter reading, because nothing carries across a break in
  continuity, so there are fewer suppressions.
- **Prime frames.** The `prime` frame is not a change set. A state that was only on the reference
  frame has never been "seen as a change", so returning to it is not a repeat.
- **Source of changed cells.** The classification uses the request's `changes` exactly as given. The
  entrant does not compare frames itself. If a listed cell did not actually change, it is still
  classified, which keeps the partition exact.
- **Unknown style fields.** Unknown fields in a `style_table` entry count as part of the state. A
  restyle that only a future field shows is therefore a different state.
- **Repeat window.** `t - t' <= window_ms` is inclusive. Two frames with equal `t` can match.
- **Unknown requests.** An unknown request type gets `{"type":"error"}`, so exactly one line is still
  answered. The mock never sends one.

## Mock discrepancies

None affect this entrant. One reporting note: the mock's `response_ms.max` includes the `hello`
round trip, so it reflects interpreter start-up rather than `separate` cost. The figures above
separate the two.

## With real recordings I would

- **Measure the first-cycle cost.** Look at the first-cycle leak on real spinners and progress
  indicators: how many ticks pass before suppression starts, across glyph counts and frame rates. If
  real loops are long (12+ frames), check whether `window_ms` needs to be above one full period plus
  one tick.
- **Check word extents.** See whether the word extent is too wide on real TUIs. Spinners glued to text
  (`⠋Loading`) still loop, but a spinner glued to a changing counter would never loop.
- **Check style churn.** Look for styled loops whose style table entries change from frame to frame
  without a visible change (cursor-line highlights, for example), because those would break repeats.
- **Check slow periodic noise.** Look at what a 2 s window misses, such as a 1 Hz clock or a blinking
  cursor at about 0.5 Hz, and whether the gauntlet's `window_ms` sweep finds a better default without
  suppressing real redraws (multi-phase shows the risk at about 1.5 s).
