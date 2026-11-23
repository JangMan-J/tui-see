# Rows compose candidate — Wave 1 local evidence

Status: independent implementation and local tests only. Not integrated, independently assessed by both teams, or selected as a project default. The main agreed compose comparison remains **rows versus objects** under matched slots; this file makes no claim about the competing method. This entrant never reads objects or oracle files. Source and generated evidence are confined to this directory; the harness reads the development oracle only when scoring.

**Historical harness caveat:** Team A identified that `Engine.frame` calls `detect` before rotating `prev`, while `detect` reads `prev`, so the tested harness compares frame k against k−2. Team A owns repair alternatives and shared assessment; production was not changed here. Retain the raw harness results/hashes below as observations of this defective engine only. Their integrated timing, coverage, transient counts and variant comparisons are **not algorithm-quality evidence** and require rebaseline after an agreed repair. Direct protocol/compose-unit checks do not invoke that engine path.

## Build and protocol

From the workspace root:

```sh
cargo build --release --offline --manifest-path entrants/compose/rows/Cargo.toml
entrants/compose/rows/target/release/rows  # JSON lines on stdin/stdout; EOF to exit
cargo fmt --check --manifest-path entrants/compose/rows/Cargo.toml
cargo clippy --offline --manifest-path entrants/compose/rows/Cargo.toml -- -D warnings
python3 entrants/compose/rows/tests/protocol.py
```

`entrant.json` requests only `cells`, which includes frame-local `styles` and `style_table`. `hello` accepts seed 17 or any other seed; the method has no random branch, so the supplied seed does not perturb output. `reset`/`prime` return `ok`; the compose request supplies both baseline and current, so the entrant keeps no frame history across them. Responses are one JSON line per input line. Diagnostics go to stderr. `image` is always null. No entrant files or scratch files are written by the program. The manifest exposes experimental `diff_scope=span|row` and `style_scope=group|cell`; defaults `span,group` are provisional **local choices**, not project-default selection.

## Function-to-experiment map

| Authored function(s) | Method and comparison / check |
|---|---|
| `main` | Protocol lifecycle, unknown fields, two independent subprocesses with byte-identical response streams in `tests/protocol.py`; the gauntlet repeats all 28 combinations. |
| `frame`, `number`, `rect` | Frame-local effective-style expansion, geometry, Unicode continuation, nested extra object fields, reindexed equal style tables, malformed input, resize/null-baseline checks in `tests/protocol.py`. |
| `row_text`, `location`, `label`, `item` | Current/gone literal labels, inclusive coordinates, styled blanks, UTF-8 byte boundary, removal and replaced baseline in `tests/protocol.py`. |
| `keyframe_row` | Whole-row current items versus splitting only at blank separators when necessary; 240×80 dense, 3001-cell spaced row, trailing blanks, indivisible 2001-byte run/grapheme and tiny-budget rejection in `tests/protocol.py`; harness keyframe coverage in `results/local-gauntlet-final/`. A split run is never silently shortened. |
| `spans` | Whole changed row versus changed spans extended to nonblank runs and one context cell, measured in `results/direct-comparison.json`. The null-refresh gauntlet emits **only keyframes** and cannot compare diff sizes. |
| `style_text`, `style_items` | Group adjacent equal effective before/after styles versus annotate per cell. `tests/protocol.py` verifies style-only blank, reindexed tables and exact old/new fg; direct item-byte and gauntlet keyframe comparisons below. |
| `transient_items` | All supplied temporal states, including replaced/reverted, exposed to rank even if the aggregate diff budget is smaller; long state text split at grapheme boundaries, indivisible long grapheme rejected. Direct protocol checks and beacon replay. |
| `compose` | Shared assembly, current-before-history ordering, required keyframe current-byte accounting, explicit error on representability conflict, motion time/rate and harness drop note. Direct tests and original-corpus gauntlet. |

`frame` expands each row's run indices against **that frame's own** effective styles. Baseline words that have changed are separate `gone` items; blank current spans are explicitly labeled. Temporal bounds are absolute request nanoseconds, not wall-clock estimates. Current keyframe items precede history so keep-order rank can retain all required current items. The code checks their combined bytes including inter-item newlines before returning them. Composition does not pre-drop transients to fit the aggregate budget. A `transients_dropped` note denotes only harness omissions; rank omission is a different, downstream question. Motion reports the request time and any supplied rate/start time without guessing meaning.

## Commands, provenance, and result artifacts

Environment: headless Linux 6.18.55-1-cachyos-lts x86_64; Rust/Cargo 1.99.0; installed release `tuisee` binary. `results/hashes-steered.txt` contains SHA-256 hashes for the seven input recordings, release entrant/harness binaries, source, current direct test and combo file; `results/result-hashes-steered.txt` hashes this note, the historical final report and direct comparison. Commands (workspace root):

```sh
python3 entrants/compose/rows/tests/protocol.py

tuisee/target/release/tuisee gauntlet \
  --recordings corpus --entrants entrants \
  --combos entrants/compose/rows/results/local-combos.txt \
  --seed 1 --jobs 4 \
  --out entrants/compose/rows/results/local-gauntlet-final
```

`results/protocol-steered.stderr` records four passing direct test cases. They include two process-response byte-for-byte comparison, literal protocol replies, reset/prime, keyframe and `keyframe:false` compose-unit requests, sparse and dense/wide screens, removal, restyle, transient replacement, oversize aggregate budget, long transient partitioning, and explicit infeasible keyframe/grapheme/budget errors. The generated direct comparison `results/direct-comparison.json` is **compose-unit diff evidence**, not live watch evidence: for one 63-column sparse replacement + three-cell restyle, span/group 216 item bytes, row/group 275, span/cell 534, row/cell 593. All four preserve current/gone and effective-style content; group reduces repeated annotations. The controlled null-refresh harness gives identical row/span keyframe text on these development recordings; no live diff-policy result exists yet.

`results/local-gauntlet-final/report.json` and `scoreboard.md` cover four local parameter variants × seven original development recordings, paired replays per combination: **28/28 deterministic**, zero violations, zero run errors *under the historical defective engine*. The run used exact detect, looping separate with its default 2000 ms window, adaptive decide at 200/1000/50 ms, null refresh, null rank, seed 1. All deliveries were keyframes. Observed default local variant delivered bytes: beacon 2570, beacon-live 2170, idle 4168, multi-phase 1285, progress 3616, scroll-log 10782, spinner-ends 810. On beacon-live it had 5 deliveries, 37 composed and 37 kept items, 4/4 supplied transient items kept; compose response p50/max 2.43/6.73 ms in the paired run at 50×50. Across these seven historical runs it emitted all 198 *then-supplied* transient items (9+4+0+5+41+132+7), with zero harness drops; null rank kept every composed item in those runs. These counts are not independent correctness claims against the intended frame stream. `results/direct-comparison.json` deliberately uses a diff budget of 4000; the separate 40-byte-budget protocol case checks that compose still offers 30 transients when their total exceeds the budget.

The historical scorer reported no source losses in these seven runs and reported scripted beacon/beacon-live flash 1/1 each; restyle coverage on both was 1/1 **geometrically**. Separately, direct text checks establish an effective-style description is present for supplied restyles. Historical default-variant change-coverage observations were beacon 2/2, beacon-live 2/2, idle 1/1, multi-phase 2/2, progress 6/51, scroll-log 9/20, spinner-ends 1/1. Do **not** attribute these integrated misses or successes to rows until the detect-reference repair is assessed and rerun. For example, this historical progress run's oracle event requests a complete row `[2,0,2,26]` and full percentage text, whereas a supplied transient covers only one digit at `[2,25,2,25]`. A distinguishing post-repair follow-up checks the actual supplied intermediate states and whether full-row reconstruction is warranted. Do not hide a composition miss inside rank or label it a source loss without evidence.

## Limits and next shared gate

The direct boundary lane rejects an indivisible >2000-byte keyframe run or grapheme, or required keyframe current text exceeding the supplied budget, without truncation. It is an explicit contract-infeasibility response (the harness records an error/violation and substitutes null); this is **not** claimed as supported success. Multi-row transient text is partitioned rather than pre-dropped, but downstream rank may omit parts, and an indivisible over-limit transient grapheme is likewise rejected. Long gone words/changed rows or excessive keyframe style annotations can also hit the item limit; those cases need separate representability-policy comparison and cannot be scored as supported. Infeasible boundary policy versus revised representability policy remains for both teams to assess. An agreed detector-reference repair and rerun of all integrated evidence, the development 24-case enriched/matched corpus, refresh-paired live diffs, rank-aware delivery and two separately authored team assessments remain open. The local variant inventory is in this file, not the shared ledger: file ownership forbids this worker from editing the shared inventory; the leads must register variants before any shared assessed comparison. No integration or default selection was performed.
