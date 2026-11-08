# jing-sight watch: entrant specification

Protocol version 2. Status: specification v4.2, 2026-10-12 13:00 (v4.1 plus the §9 coverage note on replaced changes; this is what `jing-sight gauntlet` implements). Supersedes v3 and protocol version 1. The harness that runs entrants is not built yet. This document defines the interface it will implement.

Changes from v3, after reviews 004 to 006:
- Delivery rate floor: `limits.min_delivery_ms` (default 200); an early `deliver` is deferred, not a violation (sections 3.3, 5, 6.3, 9).
- What `reset` does to a watch's pending set and deliveries (section 5).
- Live-mode timing: frames queue while an entrant works, and `detect`/`separate` run at the source's render cadence (section 8).

Changes from version 1, after review `spec-review-001`:
- Transients cover every intermediate state a cell showed since the baseline, not only states that reverted (sections 5, 6.5).
- `decide` may deliver when the animation list changed since the last delivery; new field `animations_changed` (section 6.3).
- Keyframe coverage exempts box-drawing and block-element cells from the text check and resolves nested items (section 6.5).
- The keyframe budget scales with the screen, so a full screen always fits (sections 3.3, 6.5, 6.6).
- `compose` receives `focus` and `transients_dropped` (section 6.5).
- Pixel-file lifetime stated for `detect` (section 4.1).
- Live-mode `compose` input is defined (section 5).
- The 2 ms figure is gone; `call_ms` is the only time limit (section 8).
- Restyle coverage is reported separately by the scorer (section 9).

This document is the full contract for writing an entrant. An entrant written to it plugs into `jing-sight` without changes to `jing-sight`'s code. The document deliberately says nothing about which approach is expected to do well.

## 1. What an entrant is

`jing-sight watch` sits between a terminal UI and an agent. It receives every render of a terminal pane and hands the agent only what changed since the agent's last delivery, at the right moment, with a full frame from time to time. The work is split into six steps, called slots:

| Slot | Question it answers |
|---|---|
| `detect` | Which cells changed between the previous frame and this one? |
| `separate` | Which of those changes are significant, and which are motion that carries no new information? |
| `decide` | Should the accumulated changes be delivered now, or should the engine wait? |
| `refresh` | Should this delivery be a full frame (keyframe) or a diff? |
| `compose` | What goes into the delivery? |
| `rank` | Within the size budget, in what order, and which items are kept? |

An entrant is one program that answers one slot's question. A combination picks one entrant per slot. The harness runs many combinations on the same recordings and scores them.

An entrant:
- is a separate executable in any language;
- talks to the harness only through newline-delimited JSON on stdin and stdout;
- may use any method, including small local models such as classifiers, embedders, or rankers;
- may keep state between messages.

The harness owns everything else:
- frame sources and timing;
- per-agent baselines;
- transient bookkeeping;
- the delivery header;
- the size limits;
- scoring.

## 2. Packaging

An entrant is a directory containing `entrant.json` and whatever files the entrant needs.

### 2.1 `entrant.json`

```json
{
  "protocol": 2,
  "name": "example-name",
  "slot": "decide",
  "version": "0.1.0",
  "command": ["./entrant"],
  "sources": ["cells", "image"],
  "inputs": ["cells", "pixels"],
  "params": {
    "quiet_ms": { "type": "int", "default": 100, "min": 0, "max": 5000, "doc": "Example parameter." }
  },
  "uses_model": false,
  "model": null,
  "description": "One paragraph: what the entrant does."
}
```

| Field | Type | Rules |
|---|---|---|
| `protocol` | int | Must be `2` |
| `name` | string | 1–32 characters, `a-z`, `0-9`, `-`; unique within its slot |
| `slot` | string | One of `detect`, `separate`, `decide`, `refresh`, `compose`, `rank` |
| `version` | string | Free form |
| `command` | array of strings | The program and its arguments, in any language: a compiled binary, an interpreter plus a script, or anything else that reads stdin and writes stdout. The harness runs it with the entrant directory as the working directory. No shell is involved, and the harness has no preference for any language or runtime |
| `sources` | array | Source kinds the entrant supports: `cells` (exact characters and styles) and/or `image` (pixels only). The harness does not run an entrant on a source kind it does not list |
| `inputs` | array | Optional frame fields the entrant wants (section 4.1): any of `cells`, `pixels`, `raw`, `objects`. Fields not requested are omitted. On `image` sources, `cells` and `objects` never exist |
| `params` | object | Parameters the harness may set. Each has `type` (`int`, `float`, `bool`, `string`), `default`, optional `min` and `max` (numbers), and `doc` |
| `uses_model` | bool | `true` if the entrant runs any learned model |
| `model` | string or null | When `uses_model` is true: model name, size, and where its weights are. Weights must be local files |
| `description` | string | Plain description of the method |

## 3. Process and protocol

### 3.1 Lifecycle

1. The harness starts the command. stdin and stdout are pipes; stderr is captured to a log file and not scored.
2. The harness sends `hello` (section 3.3). The entrant answers `ready` within `limits.ready_ms`.
3. The harness sends requests one at a time. The entrant answers each with exactly one response line before the next request arrives.
4. At the end, the harness closes stdin. The entrant must exit within 2 s. Otherwise it is killed; this is not a violation.

One process serves one run:
- **`detect` and `separate`:** one pane.
- **Other slots:** one watch, which is one agent watching one pane.

The entrant never serves two watches at once.

### 3.2 Message rules

- **Encoding:** each message is one line of UTF-8 JSON ending in `\n`, at most 8 MiB.
- **Message type:** every message is an object with a `type` field.
- **Unknown fields:** the entrant must ignore fields it does not know. Later protocol versions may add fields.
- **Rectangles** (`rect`): `[r0, c0, r1, c1]`, all integers, 0-based, inclusive, with `0 <= r0 <= r1 < rows` and `0 <= c0 <= c1 < cols`. `r` is the row, `c` the column.
- **Times** (`t`, and every field ending `_t`): integers, nanoseconds since the start of the run, on a monotonic clock. Durations (fields ending `_ns`) are integer nanoseconds.
- **Colours:** `"#rrggbb"` strings, lowercase.
- **Unrecoverable trouble:** the entrant may answer any request with `{"type": "error", "message": "..."}`. The harness records a violation and uses the null entrant's answer for that request (section 8).

### 3.3 `hello` and `ready`

```json
{"type": "hello", "protocol": 2, "slot": "decide", "name": "example-name",
 "params": {"quiet_ms": 100}, "seed": 1234567, "mode": "replay",
 "source": "cells", "pane": "terminal_0", "cols": 80, "rows": 24,
 "theme": {"fg": "#cccccc", "bg": "#1c1c1e"},
 "scratch_dir": "/run/user/1000/jing/sight/scratch/7f3a/decide",
 "limits": {"ready_ms": 60000, "call_ms": 2000, "budget_bytes": 4000, "keyframe_budget_bytes": 16000, "min_delivery_ms": 200}}
```

| Field | Meaning |
|---|---|
| `params` | Every parameter from `entrant.json`, with the value for this run |
| `seed` | Use it for any randomness |
| `mode` | `replay` (gauntlet) or `live` (an agent is watching). It is informational only: behaviour must be the same |
| `source` | `cells` or `image` |
| `pane` | Pane identifier, informational |
| `cols`, `rows` | Grid size at start. It can change after a `reset` |
| `theme` | The default foreground and background colours used to resolve `default` colours in frames. Image sources use the colours detected in the image |
| `scratch_dir` | The only directory the entrant may write to. It exists and is empty at start |
| `limits` | `ready_ms`: time allowed for `ready`. `call_ms`: time allowed per response. `budget_bytes` is the diff budget. `keyframe_budget_bytes` is the keyframe budget for the grid size in `hello`; after a resize it is recomputed, and every `compose` and `rank` request carries the budget that applies to it (sections 6.5, 6.6). `min_delivery_ms`: the shortest time between two deliveries of one watch (section 5) |

Response:

```json
{"type": "ready"}
```

### 3.4 `prime` and `reset`

Sent to every slot.

`reset` announces a break in continuity. A `prime` with the new reference frame follows, except after `closed`.

```json
{"type": "reset", "t": 2500000000, "reason": "resize", "cols": 100, "rows": 30}
```

`reason` is one of:
- `start`: always the first message after `hello`;
- `gap`: the source lost frames;
- `resize`;
- `closed`: the pane is gone, and no more frames follow.

`prime` gives the reference frame. For `detect` and `separate`, later frames are compared against it.

```json
{"type": "prime", "frame": { ...frame, section 4.1... }}
```

Both are answered with:

```json
{"type": "ok"}
```

## 4. Shared objects

### 4.1 Frame

One render of the pane.

```json
{
  "seq": 3,
  "t": 120000000,
  "cols": 4,
  "rows": 2,
  "cursor": null,
  "cells": [["R", "D", "Y", " "], ["界", "", " ", "x"]],
  "styles": [[[0, 3, 1], [3, 1, 0]], [[0, 4, 0]]],
  "style_table": [
    {"fg": "#cccccc", "bg": "#1c1c1e", "bold": false, "dim": false, "underline": false},
    {"fg": "#000000", "bg": "#cdcd00", "bold": true, "dim": false, "underline": false}
  ],
  "raw": ["\u001b[1;30;43mRDY\u001b[0m", "界 x"],
  "pixels": {"path": "/run/user/1000/jing/sight/scratch/7f3a/frames/3.png", "cell_w": 11, "cell_h": 24},
  "objects": [{"id": 1, "kind": "chip", "rect": [0, 0, 0, 2], "text": "RDY", "parent": null}]
}
```

| Field | Always present | Meaning |
|---|---|---|
| `seq` | yes | Frame number. It increases by 1 per frame in a run and continues across resets |
| `t` | yes | Time the frame was received |
| `cols`, `rows` | yes | Grid size |
| `cursor` | yes | `[r, c]` when the source reports a visible cursor; otherwise `null`. Zellij sources always give `null` |
| `cells` | if requested, `cells` source only | `rows` arrays of `cols` strings. Each string is the grapheme drawn in that cell. A blank cell is `" "`. The cell to the right of a wide character is `""` |
| `styles` | with `cells` | Per row, runs `[start_col, length, style_index]` covering columns `0` to `cols-1` in order, with no gaps or overlaps |
| `style_table` | with `cells` | Styles indexed by `style_index`. `fg` and `bg` are effective colours after reverse video, with defaults resolved from `theme`. Valid only for this frame |
| `raw` | if requested, `cells` source only | Rows exactly as the source delivered them, ANSI styling included. Zellij trims trailing blanks |
| `pixels` | if requested; always for `image` sources | A PNG of exactly the pane viewport, `cols × cell_w` by `rows × cell_h` pixels, top-left at cell (0, 0). For `cells` sources the harness renders it with a fixed font and the theme. The file exists only until the entrant answers the request that contains it. An entrant that compares frames, such as a `detect` entrant, must decode or copy the file before it answers, because the previous frame's file is gone by the next request |
| `objects` | if requested, `cells` source only | The numbered objects `jing-sight`'s `look` reports: `id`, `kind` (`box`, `bar`, `block`, `row`, `chip`, `rule`, `text`, `glyph`), `rect`, `text` (string or null), and `parent` (id or null) |

### 4.2 Change

```json
{"rect": [1, 9, 1, 11], "kind": "glyph", "mag": 0.8}
```

| Field | Values |
|---|---|
| `rect` | The cells covered |
| `kind` | `glyph` (characters differ), `style` (only colours or attributes differ), `both`, or `unknown` (the entrant cannot tell, which is typical for pixel methods) |
| `mag` | A number from 0 to 1 giving the strength of the change, or `null`. Informational; nothing requires it |

A list of changes means the union of their rectangles. Overlap is allowed. When overlapping changes give different `kind` values for a cell, the harness treats that cell as `both`, or as `unknown` if any of them is `unknown`.

### 4.3 Animation

```json
{"rect": [1, 14, 1, 14], "rate_hz": 12.5, "since_t": 80000000}
```

This is a region the entrant considers ongoing motion. `rate_hz` (changes per second) and `since_t` may be `null`. It is informational: it reaches `decide`, `compose` and `rank`, and goes into the delivery when an entrant chooses to include it.

### 4.4 Item

One piece of a delivery, produced by `compose` and ordered by `rank`.

```json
{"text": "r1 c9-11 \"RUN\" → \"RDY\"", "rect": [1, 9, 1, 11], "state": "current"}
```

| Field | Rules |
|---|---|
| `text` | What the agent reads. UTF-8 with no control characters except `\n`. At most 2000 bytes |
| `rect` | The cells this item describes, or `null` if it describes no particular cells |
| `state` | `current`: the present content of `rect`. `gone`: content that was in the baseline and is no longer shown. `transient`: a state the rect showed since the baseline and no longer shows, whether it reverted or was replaced. `motion`: ongoing animation. `other`: anything else |

The scorer reads `rect` and `state` to check what a delivery covered (section 9). `text` is what the agent sees, and its length is what the size measures count.

## 5. How the harness calls the slots

For each frame from the source:
1. `detect` receives the frame and returns changes.
2. `separate` receives the frame and those changes, and returns significant and suppressed changes plus animations.
3. The harness folds the significant changes into each watch's pending set. It tracks, per cell, the baseline state and every state shown since, with the time each state started and ended. At delivery, every state a cell showed since the baseline that is not its current state is a transient. That includes states that reverted (`RUN → ERR → RUN`) and states that were replaced (`RUN → ERR → RDY`: `ERR` is a transient and `RDY` is the current state). Adjacent cells whose transient runs start and end together are merged into one transient rectangle. The harness keeps at most 256 transients per delivery, dropping the oldest, and reports how many it dropped.
4. `decide` is called for each watch, with `trigger: "frame"`.

When a watch has an armed wake time (from a `decide` answer) and that time passes with no frame in between, `decide` is called with `trigger: "wake"`. A frame arriving first cancels the armed wake. Each watch has at most one armed wake.

**Rate floor.** A watch delivers at most once per `limits.min_delivery_ms` (default 200 ms, so at most five deliveries per second). When `decide` answers `deliver` before `baseline_t + min_delivery_ms`, the harness defers it: it arms the watch's wake at that time and asks `decide` again then, with `trigger: "wake"`. The deferred answer is not a violation and is counted on the scoreboard. Frames that arrive before the floor passes are processed as usual, and each one calls `decide` again. The floor is measured from `baseline_t`, so the first delivery of a watch is also subject to it.

**Reset.** On `reset`, the harness clears the watch's pending set and any armed wake, and the `prime` frame that follows becomes the baseline. No delivery is produced and `deliveries` does not increase. The next delivery is a forced keyframe (below), which shows the whole new screen.

When `decide` answers `deliver`:
1. The harness decides whether this is a keyframe. Some keyframes are forced:
   - the first delivery of a watch;
   - the first delivery after a `gap` or `resize`;
   - an agent's explicit request.

   Otherwise `refresh` is asked.
2. `compose` builds the items.
3. `rank` orders and selects them.
4. The harness writes the delivery: its header line, then the selected items' `text`, one per line.
5. The watch's baseline becomes the current frame, and its pending set is cleared.

In live mode, the agent may collect a delivery some time after `decide` answered `deliver`. Frames that arrive in between go through `detect` and `separate` as usual and are folded into the pending set. `compose` then receives the frame current at collection time, with `significant`, `transients`, `since_baseline_ns` and `frames_folded` computed against that frame. The entrant always sees a consistent request. `refresh` is asked once, at collection time.

## 6. The slots

Each slot below lists its request, its response, and the rules the harness checks. Section 7 defines each slot's null entrant: the floor of the scoreboard, and the answer the harness substitutes after a violation.

### 6.1 `detect`

Request, once per frame after the reference frame:

```json
{"type": "detect", "frame": { ...frame... }}
```

Compare `frame` with the previous frame: the one from the latest `prime` or `detect` message.

Response:

```json
{"type": "changes", "seq": 3, "changes": [{"rect": [0, 0, 0, 2], "kind": "glyph", "mag": null}]}
```

Rules:
- `seq` equals the request frame's `seq`.
- An empty `changes` list means nothing changed.
- When the frame is identical to the previous frame (same cells and styles, or same pixels), `changes` must be empty.

### 6.2 `separate`

Request, once per frame, after `detect`:

```json
{"type": "separate", "frame": { ...frame... },
 "changes": [{"rect": [0, 0, 0, 2], "kind": "glyph", "mag": null}, {"rect": [1, 14, 1, 14], "kind": "glyph", "mag": null}]}
```

Response:

```json
{"type": "separated", "seq": 3,
 "significant": [[0, 0, 0, 2]],
 "suppressed": [{"rect": [1, 14, 1, 14], "label": "spinner"}],
 "animations": [{"rect": [1, 14, 1, 14], "rate_hz": 12.5, "since_t": 80000000}]}
```

Rules:
- Every cell inside the request's changes appears in `significant` or in `suppressed`, but not in both.
- No cell outside the request's changes appears in either list.
- `label` is a free string of at most 40 characters.
- `animations` may cover any cells, including unchanged ones.

### 6.3 `decide`

Request, after every frame and at an armed wake time:

```json
{"type": "decide", "t": 1580000000, "trigger": "frame", "seq": 19,
 "pending": {"cells": 3, "touched": 7, "first_t": 1000000000, "last_t": 1540000000, "frames": 12, "transients": 1},
 "baseline_t": 950000000, "deliveries": 2,
 "recent_frames_t": [1420000000, 1500000000, 1540000000, 1580000000],
 "recent_changes_t": [1000000000, 1500000000, 1540000000],
 "animations": [{"rect": [1, 14, 1, 14], "rate_hz": 12.5, "since_t": 80000000}],
 "animations_changed": true,
 "frame": { ...frame, only if "inputs" requests any frame field... }}
```

| Field | Meaning |
|---|---|
| `t` | Now |
| `trigger` | `frame` (a frame just arrived) or `wake` (the armed wake time arrived) |
| `seq` | Latest frame seq |
| `pending.cells` | Cells that changed significantly since the baseline and still differ from it |
| `pending.touched` | Cells that changed significantly since the baseline, including ones that reverted |
| `pending.first_t`, `pending.last_t` | Times of the first and latest significant change since the baseline, or `null` |
| `pending.frames` | Frames received since the baseline |
| `pending.transients` | Transients since the baseline |
| `baseline_t` | Time of the last delivery, or the start of the watch |
| `deliveries` | Deliveries so far in this watch |
| `recent_frames_t` | Receive times of the latest frames, at most 32, oldest first |
| `recent_changes_t` | Times of the latest frames that had a significant change, at most 32, oldest first |
| `animations` | From the latest `separate` response |
| `animations_changed` | Whether `animations` differs from the list at the time of the last delivery (or from empty, before the first delivery). Compared as sets of `rect`, ignoring `rate_hz` and `since_t`. An animation that stops by being replaced with new content shows up here as well as in `pending`. A pane that stops rendering altogether produces no frames and no `separate` calls, so a frozen animation is not reported until the next frame; the delivery header and the live timeout message report the time since the last frame |

Responses:

```json
{"type": "hold", "wake_t": 1630000000}
```

```json
{"type": "deliver", "settled": true, "reason": "quiet 50 ms"}
```

Rules:
- `wake_t` is an integer greater than `t`, or `null` (no wake).
- `deliver` requires `pending.cells > 0`, `pending.transients > 0`, or `animations_changed`.
- `deliver` earlier than `baseline_t + limits.min_delivery_ms` is deferred to that time, not refused (section 5). An entrant that wants no deferrals can hold with `wake_t` at the floor.
- `reason` is at most 80 characters. The harness shows it in the delivery header.
- **Cap:** if changes stay pending for 5 s after `pending.first_t` without a `deliver`, the harness delivers with `settled: false` and reason `cap`, and records a violation.

### 6.4 `refresh`

Request, for each delivery that is not a forced keyframe:

```json
{"type": "refresh", "t": 1580000000, "since_keyframe_ns": 12500000000, "deliveries_since_keyframe": 4,
 "changed_cells": 3, "total_cells": 2400, "settled": true}
```

Response:

```json
{"type": "refresh", "keyframe": false}
```

### 6.5 `compose`

Request, for each delivery:

```json
{"type": "compose", "t": 1580000000, "keyframe": false, "budget_bytes": 4000,
 "baseline": { ...frame... }, "current": { ...frame... },
 "significant": [[1, 9, 1, 11], [1, 0, 1, 6]],
 "transients": [{"rect": [4, 8, 4, 11], "text": "K7Q2", "from_t": 1500000000, "to_t": 1540000000}],
 "transients_dropped": 0,
 "animations": [{"rect": [1, 14, 1, 14], "rate_hz": 12.5, "since_t": 80000000}],
 "focus": "waiting for the export to finish",
 "settled": true, "since_baseline_ns": 630000000, "frames_folded": 12}
```

| Field | Meaning |
|---|---|
| `keyframe` | Whether this delivery is a full frame |
| `budget_bytes` | For diffs, `limits.budget_bytes`. For keyframes, `max(16000, 4 × cols × rows + 64 × rows)` for the current grid, so a full screen of text always fits. It covers item text only, including the newlines between items |
| `baseline` | The frame last delivered to this watch; `null` for the first delivery |
| `current` | The frame being delivered |
| `significant` | Cells that changed significantly since the baseline and still differ from it |
| `transients` | Every state a rectangle showed since the baseline that is not its current state (section 5, step 3), oldest first. `text` is what the rect showed (`cells` sources), or `null` (`image` sources). `from_t` and `to_t` are when that state started and ended |
| `transients_dropped` | Transients the harness left out of the list because it keeps at most 256 |
| `focus` | A string the agent supplied about what it is trying to do, or `null` |
| `settled` | From `decide` |
| `since_baseline_ns`, `frames_folded` | Time since the baseline, and frames received since then |

Response:

```json
{"type": "composed",
 "items": [
   {"text": "r1 c9-11 \"RUN\" → \"RDY\"", "rect": [1, 9, 1, 11], "state": "current"},
   {"text": "flash r4 c8-11 \"K7Q2\" for 40 ms", "rect": [4, 8, 4, 11], "state": "transient"}
 ],
 "image": null}
```

Rules:
- `items` may be empty for a diff.
- `image`: `null`, or a path to a PNG the entrant wrote inside `scratch_dir`, at most 8 MiB. Its size is counted separately from text.
- **Keyframes on `cells` sources:**
  - every cell whose character is not `" "` or `""` lies inside the `rect` of at least one `current` item;
  - a run is a maximal sequence of cells on one row whose characters are not `" "` or `""` (so a single space ends a run); a cell whose character is in the box-drawing block (U+2500–U+257F) or the block-elements block (U+2580–U+259F) also ends a run and is exempt from the text check, though it must still lie inside some `current` item's rect;
  - each run must be a substring of the `text` of the smallest `current` item whose `rect` contains the whole run. Other items that also contain the run are not checked, so a box item that carries only its title is fine while its contents are covered by smaller items. The comparison collapses whitespace.
- **Keyframes on `image` sources:** `image` must not be `null`.
- **Size:** item text over the budget is allowed here, because `rank` enforces the budget.

### 6.6 `rank`

Request, for each delivery:

```json
{"type": "rank", "t": 1580000000, "keyframe": false, "budget_bytes": 4000,
 "header": "terminal_0 · delivery 3 · diff · +0.63 s since delivery 2 · 12 frames · settled: quiet 50 ms",
 "items": [ ...items from compose, in compose's order... ],
 "focus": "waiting for the export to finish",
 "frame": { ...frame, only if "inputs" requests any frame field... }}
```

`focus` is a string the agent supplied about what it is trying to do, or `null`.

Response:

```json
{"type": "ranked", "keep": [1, 0]}
```

Rules:
- `keep` lists indices into `items`, in the order they appear in the delivery, each at most once.
- The `text` of the kept items plus one newline between consecutive items is at most `budget_bytes`.
- On keyframes, every `current` item must be kept. The keyframe budget is computed so that a full screen of text fits (section 6.5), so this is always possible.
- If the kept items exceed the budget, the harness drops items from the end of `keep` until they fit, and records a violation.

## 7. Null entrants

The harness has these built in. They define the floor, and they answer in place of an entrant after a violation.

| Slot | Null behaviour |
|---|---|
| `detect` | Every cell changed: one change covering the whole grid, kind `unknown` |
| `separate` | Every input cell is significant; nothing suppressed; no animations |
| `decide` | `deliver` with `settled: false` and reason `null` whenever delivery is allowed; otherwise `hold` with `wake_t: null` |
| `refresh` | `keyframe: true` |
| `compose` | One `current` item per row that has a non-blank character: the row's text with trailing blanks removed, `rect` covering the row; no image. This satisfies the keyframe rules of section 6.5 |
| `rank` | Keep items in order until the next one would exceed the budget |

Oracle entrants, which read fixture ground truth, also exist inside the harness. They are measuring instruments and are never written externally.

## 8. Rules for every entrant

1. **Deterministic.** The same `hello` and the same sequence of requests must produce the same responses, byte for byte. Use `seed` for randomness. Do not read the wall clock or any time source to make decisions; use `t`. Measuring your own runtime for logging is fine.
2. **Isolated.**
   - Read only the entrant's own directory, `scratch_dir`, and files named in requests.
   - Write only to `scratch_dir`.
   - No network access.
   - No other processes, apart from the entrant's own children.
3. **Bounded.**
   - Answer `hello` within `limits.ready_ms` (default 60 s, for loading models).
   - Answer each request within `limits.call_ms` (default 2000 ms). This is the only time limit. There is no separate target; CPU time per request is reported on the scoreboard and compared, not judged.
   - In live mode, frames are not dropped while an entrant works; they queue, and the entrant's response time adds to the agent's latency. `detect` and `separate` are called once per frame, at the source's render cadence: about 80 ms between frames from Zellij on an animated screen, and as little as 10 ms when a program writes in bursts (a 40 ms flash produces its own frame). Answer well inside that. In replay the clock is virtual and a slow entrant does not feel this, so measure your own time.
   - Use at most 4 GiB of memory.
   - The host has no GPU.
4. **Neutral to content.** Do not detect or special-case specific screen text, programs, or fixtures. Scored runs use recordings that entrant writers have not seen.
5. **Honest output.** Responses must follow the schemas exactly. Item `rect` and `state` must describe what the item's `text` says.

**Violations:** the harness checks every rule it can, on every request. Each violation is recorded with the request that caused it, and the null entrant's answer replaces the bad response for that request. The run continues. The scoreboard shows the violation count next to every combination that includes the entrant. A run with any determinism violation is marked invalid.

**Violation reasons:**
- invalid JSON or schema;
- late response;
- `seq` mismatch;
- an identical frame reported as changed (`detect`);
- a classification that does not partition the input (`separate`);
- `wake_t` not in the future, or `deliver` with nothing pending and no animation change (`decide`);
- keyframe coverage or text failure (`compose`);
- bad indices, over budget, or a dropped keyframe item (`rank`);
- a non-deterministic replay;
- a write outside `scratch_dir`, when detected.

## 9. How entrants are scored

There is no single score. For each combination and each recording, the scoreboard reports:
- bytes and estimated tokens delivered, with images counted separately;
- number of deliveries, and how many delivered no scripted change;
- peak deliveries per second; deliveries made exactly at the rate floor, whether the entrant held until it or the harness deferred to it; and how many `deliver` answers the harness deferred (informational: a hold at the floor and a deferred `deliver` are the same delivery);
- scripted changes that reached a frame but were never covered by a delivery;
- scripted transients reported;
- latency from a scripted change to the delivery that covers it;
- deliveries marked settled while a scripted redraw phase was still in progress;
- deliveries during scripted idle stretches;
- CPU time per request, per entrant;
- violations.

**Coverage.** A delivery covers a scripted change when:
- an item with `state: "current"` has a `rect` containing the changed cells; and
- for changes with text, the item's `text` contains the new text.

A scripted change that was replaced on screen before any delivery reaches the agent as a transient (section 5, step 3), so an item with `state: "transient"` whose `rect` contains the cells and whose `text` contains the change's text also covers it. For changes whose `rect` spans several rows, the rows may be covered by different items.

A scripted transient is covered by an item with `state: "transient"` whose `rect` contains it and, on `cells` sources, whose `text` contains the transient's text. Changes the source never showed in any frame are reported as source losses and not charged to any entrant.

For a scripted change that alters only colours or attributes, the text test is vacuous, so coverage of such changes is reported as its own column ("restyles covered") rather than mixed with text changes. It counts an item as covering the change when the item's `rect` contains the cells and its `state` is `current`.

**Recordings.** Writers receive development recordings with their ground-truth logs. Scored runs use separate recordings that writers have not seen.

## 10. Example: a complete `decide` session

Requests are marked `→`, responses `←`. Frames are omitted because this entrant requests no frame fields.

```text
→ {"type":"hello","protocol":2,"slot":"decide","name":"example-name","params":{"quiet_ms":100},"seed":1,"mode":"replay","source":"cells","pane":"terminal_0","cols":80,"rows":24,"theme":{"fg":"#cccccc","bg":"#1c1c1e"},"scratch_dir":"/tmp/s","limits":{"ready_ms":60000,"call_ms":2000,"budget_bytes":4000,"keyframe_budget_bytes":16000,"min_delivery_ms":200}}
← {"type":"ready"}
→ {"type":"reset","t":0,"reason":"start","cols":80,"rows":24}
← {"type":"ok"}
→ {"type":"prime","frame":{"seq":0,"t":0,"cols":80,"rows":24,"cursor":null}}
← {"type":"ok"}
→ {"type":"decide","t":80000000,"trigger":"frame","seq":1,"pending":{"cells":1,"touched":1,"first_t":80000000,"last_t":80000000,"frames":1,"transients":0},"baseline_t":0,"deliveries":0,"recent_frames_t":[0,80000000],"recent_changes_t":[80000000],"animations":[],"animations_changed":false}
← {"type":"hold","wake_t":180000000}
→ {"type":"decide","t":180000000,"trigger":"wake","seq":1,"pending":{"cells":1,"touched":1,"first_t":80000000,"last_t":80000000,"frames":1,"transients":0},"baseline_t":0,"deliveries":0,"recent_frames_t":[0,80000000],"recent_changes_t":[80000000],"animations":[],"animations_changed":false}
← {"type":"deliver","settled":true,"reason":"quiet 100 ms"}
→ {"type":"decide","t":200000000,"trigger":"wake","seq":1,"pending":{"cells":1,"touched":1,"first_t":80000000,"last_t":80000000,"frames":1,"transients":0},"baseline_t":0,"deliveries":0,"recent_frames_t":[0,80000000],"recent_changes_t":[80000000],"animations":[],"animations_changed":false}
← {"type":"deliver","settled":true,"reason":"quiet 100 ms"}
```

The first `deliver` came 180 ms after `baseline_t`, inside the 200 ms floor, so the harness deferred it and asked again at 200 ms. The harness then delivers. stdin closes at the end of the recording, and the entrant exits.

## 11. Checking an entrant

The harness will provide `jing-sight entrant check <dir> [--recording <file>]`. It will run the entrant against development recordings, apply every rule in section 8, run it twice to check determinism, and print the violations. Until that command exists, the examples in sections 6 and 10 are the reference for message shapes.

## 12. Built-in entrants and the preset

`jing-sight` answers these entrants in-process (no subprocess, no `entrant.json`); name them in a combination like any other. A same-named directory under `--entrants` wins.

| slot | name | what it does |
|---|---|---|
| detect | `exact` | Per-cell comparison with the previous frame. C-W1: dispatched before any request is built, rows that are normalized-equal are skipped by a borrow-only comparison, so an unchanged frame allocates nothing. Output is identical to the per-cell `sig` scan. |
| separate | `looping` | Word-expanded, 8-adjacent regions of changed cells (wide-character continuations belong to their word); a region is suppressed when its (predecessor change sets, change set) key already occurred within `window_ms` (default 2000). A counter that shows new values stays significant; spinners and cycling glyphs become `animations` with a measured `rate_hz`. Port of the origin's `entrants/separate/looping`. It does not catch a monotonically counting clock; no loop-based separator does. |
| separate | `recurrence` | Per-cell recurrence (`n=3`, `window_ms=2000`). Loses the units digit of fast counters (a 10 Hz "Progress: NN%" collapses to "ongoing animation at 10 Hz"). Kept for comparison. |
| decide | `adaptive` | Quiet (`quiet_ms=200`) and cap (`cap_ms=1000`, never more than 4500 ms) windows double for every consecutive frame interval shorter than `fast_ms` (50); they return to base once no frame arrives for `fast_ms`. Only an animation that LEFT the list counts as deliverable activity. Holds to the rate floor instead of being deferred. Port of the origin's `entrants/decide/adaptive`. |
| decide | `quiet` | Quiet window plus cap. Kept for comparison. |
| refresh | `cadence` | Keyframe on a period, on a diff count, or when more than half the cells changed. |
| compose | `objects` | Object-aware items. |
| rank | `state-priority` | Mandatory `current` items first on keyframes, then by state priority within the byte budget. |

`--combo preset` (also `default`) is `detect=exact separate=looping decide=adaptive refresh=cadence compose=objects rank=state-priority`.
