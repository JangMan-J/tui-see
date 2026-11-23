# compose entrant `objects`: implementation and local candidate evidence

Owner: `compose-objects` (Team B executor). Date: 2026-10-12. Protocol 2, spec v4.2.
Status: Wave 1 candidate implementation with local tests. This is **not** an
assessment, an integration, or a default selection. Both teams still have to
assess every result below, and the leads must resynchronize.

Inputs read: `AGENTS.md`, `packets/compose/COMMON.md`, `packets/compose/objects.md`,
`tuisee/docs/entrant-spec.md`, `verification/two-team/README.md` and `wave1.md`, the harness source
(`engine.rs`, `null.rs`, `score.rs`, `frames.rs`, `look.rs`, `shapes.rs`, `screen.rs`, `entrant.rs`),
the public development recordings, Team B's public enriched copies and manifests, and the two public
boundary probes. The rows packet, the rows entrant, and every compose design were not read. No held-out
data was used. No file outside `entrants/compose/objects/` was changed.

## Build and run

```sh
entrants/compose/objects/build.sh          # cargo build --release --offline --bin objects
entrants/compose/objects/reproduce.sh      # build, tests, harness lanes, perf, provenance, comparison
```

- Executable: `./target/release/objects` (in `entrant.json` `command`). The only runtime dependency is `serde_json`.
- Tests link the `tuisee` library as a **dev-dependency only**, so every keyframe is checked with the harness's
  own `check_keyframe`, and frames come from tuisee's own frame writer (real `tui_look` objects).
- Manifest inputs are `cells` and `objects`, and the source is `cells`. `image` is always `null`, no model is used,
  and nothing is written. The entrant never reads a clock for decisions: it logs its own runtime to stderr only.

| Param | Values (default first) | Alternative it selects |
|---|---|---|
| `repair` | `rowgap`, `cluster`, `none` | Keyframe coverage repair (`none` is an ablation) |
| `group` | `objects`, `cells` | Change grouping for diffs and keyframe change notes (`cells` is an ablation) |
| `history` | `object`, `supplied` | Transient description (`supplied` is an ablation) |
| `missing` | `cells`, `error` | Frames without `objects`: explicit fallback or explicit error |

The defaults only make the entrant runnable. They are not a selected winner. Combos should name the variant
explicitly, for example `compose=objects(repair=cluster)`.

## Method

### Keyframes (spec 6.5)

1. **Object items.** There is one `current` item per supplied object, with the object's rect. Kinds are worded as
   geometry: `text`, `glyph`, `small fill` (chip), `filled row`, `full-width bar`, `filled block`, `box`, and `line`
   (rule). A chip is never described as a button. Object ids and `parent` are never used.
2. **Ownership.** Runs are computed exactly as the checker does: maximal non-blank cells, where box-drawing and
   block cells end a run and `""` continuation cells are blank. Each run is assigned to the smallest current item
   containing it, with the harness's tie rule (the first in item order among equal areas). Items are sorted by
   (row, column, area descending) and the sort is stable.
3. **Text from cells.** Each item's text holds exactly the runs it owns, quoted raw. Owned runs on a row merge across
   at most 4 blank cells. An `at cX-Y` suffix appears when the content does not fill the rect. Multi-row items list
   `rN cX-Y "…"` segments. A box that owns no run is geometry only (`current box r0-5 c0-23`). Object `text` fields
   are compared with cells for diagnostics only.
4. **Repair** (`repair`). Runs that no single item contains, and box or block cells that no item covers, get `cells`
   items:
   - `rowgap`: per-row pieces joined across one cell.
   - `cluster`: bounding boxes of 8-connected pieces.
   - `none`: no repair (an ablation that fails the keyframe check whenever objects leave a gap).
5. **Per-item limit.** An item over 2000 bytes first drops its style annotations. It is then split into one-row chunks
   of consecutive owned runs. A chunk that fits only without a header is emitted header-free and announced in an
   `other` item. A run over 2000 bytes, or a non-whitespace control character in a run, is returned as an explicit
   `error` that starts with `contract infeasible:`. Nothing is truncated.
6. **Budget ladder.** The required `current` total, including the newlines between items, must fit `budget_bytes`.
   The ladder tries, in order:
   1. objects with styles;
   2. objects without styles;
   3. one item per row extent;
   4. rows without headers.

   A level other than the first is announced. If no level fits, the entrant returns a `contract infeasible` error.
7. **Self-check.** Before answering, the entrant runs a mirror of `check_keyframe` plus the item rules. A failure
   returns an `internal:` error, except under the `none` ablation, where the failure is only logged.
8. **Extras.** On keyframes with a baseline, changes since the previous delivery become `gone` items (baseline text
   that is no longer shown, with the current text) or `other` style notes. Then come transients, motion items, and
   history-loss notes. None of these are `current`, so rank may drop them.

### Diffs

Changed cells come from `significant`. In `group=objects` mode they are joined through the smallest one-row object
(`text`, `glyph`, `chip`, `row`) that contains them in the current frame and in the baseline frame. Consecutive
changed cells also join. The resulting span widens to those objects. In `group=cells` mode only consecutive changed
cells join.

Each span becomes one of:

- `current` with the baseline text: `current text r1 c9-11 "RDY"; baseline "RUN"`.
- `gone` when the current span is blank: `gone text r3 c0-5 "beacon" (baseline, no longer shown); now blank`.
- `current … same characters as baseline; style changed[ on blank cells]: c0-9 bg #0000ee→#1c1c1e`.

The smallest containing box or fill is named as context, for example `; inside box r0-2 c0-13`. A span over 2000
bytes splits by columns, never inside a wide character.

Frames without `objects` use cell runs joined across one blank as fallback geometry. One `other` note announces
the fallback.

### History, motion, losses

- Every supplied transient becomes an item, so composition never pre-drops one. Each item carries its rect, its
  text, `shown from X ms to Y ms (D ms)`, `no longer shown`, the current text, and either `replaced` or
  `now back to the baseline`.
- `history=object` adds a reconstruction. When the transient lies inside a larger one-row object, and every other
  cell of that object is known for the interval, the item covers the object, for example
  `transient text r0 c0-10 "beacon K7Q2" …; reconstructed from the supplied intermediate state r0 c7-8 "K7" (…)`.
  A cell counts as known when it is covered by a transient spanning the interval, or when it is non-significant,
  not in any overlapping transient, and outside every animation. Otherwise the object is named as context only.
  Nothing is guessed.
- Each animation becomes a `motion` item with its rate, its `since` time, and the current glyph.
- `transients_dropped > 0` becomes an `other` history-loss note, which separates harness drops from composition.
- Other `other` notes announce:
  - a missing baseline, with the full screen following as `current` items;
  - a baseline grid of a different size;
  - malformed objects that were ignored;
  - a ladder level other than the first;
  - header-free items.

## Method-specific questions

- **Nested rectangles.** Ownership follows the checker's smallest-container rule exactly, so nested children carry
  their text and containers carry geometry. Tests: `nested_boxes_give_inner_text_to_the_smallest_item` and
  `equal_area_and_identical_rects_follow_the_first_in_order_rule`.
- **Removed object.** A removed object becomes a `gone` item with the baseline object's rect and text and `now blank`.
  A moved object becomes `gone` at its old rect plus `current` at its new rect. Evidence: `public-objects/objects-1`
  under `reports/direct/`.
- **Ids or boundaries that change without content changes.** Such changes produce nothing, because only
  `significant` cells drive diffs. Test: `motion_items_and_unchanged_geometry`.
- **Text outside objects.** It is covered by repair (`rowgap` or `cluster`). A run that tui_look splits at a
  background change is a real gap. Test: `runs_cut_by_object_boundaries_are_repaired_and_the_ablation_fails`.
- **Cost against benefit.** Object geometry costs bytes (headers and per-object items). It buys:
  - container context and object-level grouping (scroll-log diffs read as whole lines instead of single digits);
  - history reconstruction.

  The scorer penalizes tight rects. See the findings below; this question remains open for assessment.

## Function → alternative → experiment map

| Function (authored) | Alternatives | Experiments (tests; lanes) |
|---|---|---|
| Keyframe coverage repair | `rowgap`, `cluster`, `none` | `rowgap_and_cluster_repairs_differ…`, `runs_cut…`; direct lanes; gauntlet lanes |
| Change grouping / matching (no id identity) | `objects` (overlap through one-row objects of both frames), `cells` | `diff_replacement_partial_removal_and_new_text`, `missing_objects…`; all lanes |
| Transient description | `object` (reconstruct), `supplied` | `every_transient_is_offered…`; all lanes |
| Missing-object handling | `cells` fallback, `error` | `missing_objects_fall_back_or_error_explicitly`; the `original` lane with `rowgap-objects-missing-error` |
| Keyframe budget ladder | 4 levels; infeasible → error | `keyframe_budget_ladder_and_infeasible_budget` |
| Per-item limit | split, header-free, infeasible error | `run_that_fits_only_without_a_header…`, `oversized_indivisible_run…`, `long_diff_items_split…`, `public_boundary_probes_are_explicit_errors` |
| Style description | per-range transitions, blank cells marked | `diff_style_only_changes_including_blank_cells`, `equal_text_with_different_styles…` |
| Unicode | raw graphemes, continuation-aware coordinates and splits | `narrow_wide_character…`, `diff_wide_character_replacement`, `large_dense…` (240×80 wide), `control_characters…` |
| Null baseline / reset / resize | stateless compose; note on size mismatch | `null_baseline_diff_and_keyframe_with_baseline_notes`; `public-objects/reset-*` direct lane |

**Open:** the inventory still has to record these as compose sub-method alternatives. They were added and tested
inside this executor's scope, and `verification/two-team/README.md` is outside it. The shared inventory gains them
when the leads record them.

## Evidence

All paths are under `entrants/compose/objects/reports/`. `provenance.txt` holds SHA-256 for:

- the harness binary and its sources;
- every input frames file;
- the entrant binary and its sources;
- every report file.

`comparison.md` is generated by `summarize.py` from the raw reports.

### 1. Unit tests (`tests.log`)

The suite has 23 tests: 20 in `tests/compose.rs` and 3 in `tests/protocol.rs`. All pass with
`cargo test --offline --release`.

### 2. Direct protocol lane (`direct/`)

This is compose-unit evidence, not live watch evidence.

**Inputs.** The lane covers 38 recordings:

- `original`: 7, mostly without objects; this is the robustness lane;
- `enriched-v2`: 7;
- `public-objects`: 24.

For each recording the lane sends:

- `reset` and `prime` as in the engine, with recorded resets honored;
- a null-baseline first keyframe;
- a keyframe and a diff request every ≤5 frames;
- a whole-epoch window, so every intermediate state arrives as a transient;
- 2 malformed lines.

Significant cells and transients are computed the harness's way from adjacent frames, with every changed cell
treated as significant. There are 6 hello variants.

**Results.**

- Each stream ran twice and the two runs are byte-identical.
- Every keyframe passes the real `check_keyframe` in every variant except `none`.
- Every item is ≤2000 bytes (the largest of 57k is 289 bytes). Every keyframe's current total is within budget.
- Transient items are at least the supplied transients in every request (for example 1547/1547 diff transients on
  `public-objects`).
- `missing=error` returns errors only for frames that have no objects.
- The `none` ablation fails 55 original-lane keyframes and 0 enriched or public keyframes.

Responses are in `direct/<lane>/<name>.<variant>.responses.ndjson`, with requests alongside and `direct/summary.json`.

### 3. Boundary lane (`boundary/`)

Both public probes, a 2001-byte run and a 2003-byte grapheme, get `contract infeasible: keyframe run …` errors,
deterministically.

### 4. Corrected harness (`harness-corrected-b784/`)

These runs use the debug `tuisee` binary with SHA-256 `b784ce7a…70e4` and repair A (`engine.rs` `4d047baf…`).

- The combos run `detect=exact separate=looping decide=adaptive` with null refresh and null rank, so every delivery
  is a keyframe.
- The lanes are `original`, `enriched-v2` and `public-objects`, with a smoke run on enriched `beacon-live`.
- All 228 runs are deterministic, with no run errors.
- The only violations are 38 from the `none` ablation, on the original lane.

### 5. Historical harness (`harness-historical-3dfc/`)

These are the pre-repair runs with release binary `3dfc7485…`. They are preserved as recorded and are not quality
evidence.

### 6. Performance (`perf/`)

A 240×80 dense screen with wide characters, in the cell-fallback lane, runs in release mode:

| Request | Time |
|---|---|
| Keyframe | 10 ms |
| Keyframe with baseline and change notes | 21 ms |
| Full-screen diff | 14 ms |

Two runs are byte-identical. `call_ms` is 2000.

## Results to assess (corrected harness, keyframe-only; see `comparison.md`)

**Regression target.** The flash is fixed: transients are reported 2/2 on original and enriched-v2 against the null
control's 0/2, and 4/8 against 0/8 on public-objects.

**Scorer coverage.**

| Lane | null control | objects (`rowgap` or `cluster`, `history=object`) | Notes |
|---|---|---|---|
| enriched-v2 | 23/79 | 20/79 | `history=supplied` 15/79 |
| public-objects | 42/633 | 530/633 (`group=cells` 531) | — |

The gains come from transient items covering scripted changes that were replaced before delivery: on flood-0,
258/258 against 3/258.

The losses come from tight object rects against wider oracle rects or multi-word event text:

- progress bar rows `[…]  6%`;
- `status: done` over the old `status: waiting` extent;
- `👩‍💻  x` split into two objects;
- multi-phase rect columns past the text.

Team B's calibration names this pattern `split-current` granularity disagreement. Null's full-row items also pass
`objects-1` `child-baseline` with the child at its new position, which is a `wrong-coordinate` false pass.

**Repair alternatives.**

- On the enriched and public lanes, objects fully cover every keyframe (`none` has 0 violations). `rowgap` and
  `cluster` therefore produce identical output there, and these lanes cannot distinguish them.
- On the missing-object lane, `cluster` is worse under the scorer: 12/79 against 20/79. It joins vertically
  adjacent words into column clusters and splits `export ok`. That makes column-wise multi-row items, which read
  badly on logs (`direct/original/scroll-log.cluster-objects…`).

**Grouping.** `group=cells` (single-digit items like `"5"; baseline "1"`) and `objects` (whole lines) score the same
on the keyframe-only gauntlet. They differ in the direct diff text. Judging that readability needs the independent
transcript assessment.

**Bytes.** Objects deliver roughly 9× the null control's bytes on enriched-v2 (58156 against 6590). The causes:

- object headers, coordinates and styles;
- `gone` change notes;
- every transient.

Rank, not compose, must apply the budget. Null rank keeps items in order until the next one would exceed the budget.

## Known failures, limitations, and distinguishing tests

Report separately to the harness or scorer owners:

- **Partial transients.** Harness transients contain only the changed cells (`flash` to `final` gives `lash`). A cell
  that changed exactly once (baseline to current) carries no change time, so `history=object` cannot reconstruct
  `flash` in `readers-*`. It reports the supplied cells honestly.
  - Distinguishing test: a harness that supplies per-cell change times, or Team B's strict evaluator.
- **Reset recordings.** `reset-0` and `reset-1` produce 0 deliveries with null refresh and adaptive decide. This is
  harness or decide behavior, not compose.
- **Partial flood coverage.** `flood-1` covers 226/299 with 89 supplied transients. The missing states are absent from
  harness history (possibly equal-time merging or history merging; the history audit is open).
- **Null fallback after an error.** After a compose error the harness substitutes null compose, which can itself break
  the item limit on infeasible inputs. This is a boundary-policy issue (Team A).
- **Style-only transients.** Transient styles are not in the protocol. A style-only intermediate state reads
  `the same characters are shown now (transient styles are not supplied)`.

Limitations of this entrant:

- The scorer's restyle column (2/2) does not show that styles are described usefully. The text (`style changed: …`)
  needs the independent transcript assessment.
- The mixed-style note `[mixed styles]` does not list each style.
- The over-limit split of a diff's single description uses char-boundary `part k of n` pieces, which can split a
  combining sequence. This case is unreachable on representable lanes.
- No refresh entrant was runnable here (Team A's refresh entrants had no built source), so integrated diff savings
  are untested. Diff evidence is direct only.
- `MERGE_GAP=4` and the one-cell `rowgap` join are fixed constants and have not been compared.

**Open:** cross-team assessments of every result above, the decision, and both leads' resynchronization. These
unblock on separately authored Team A and Team B assessments recorded in shared files.

**Open:** the integrated comparison with the rows method, matched refresh, and rank. This unblocks in the leads'
later wave.
