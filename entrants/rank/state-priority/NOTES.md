# state-priority rank — wave 1 local result

Owner: state-priority team. Protocol 2, rank slot, deterministic JSON lines. These are direct entrant results, **not** harness/gauntlet results or a selected default. No production harness or competing rank files were changed or inspected.

## Functions and experiment map

| Function | Compared methods / invariant | Evidence |
|---|---|---|
| `rank` mandatory reservation | Both methods reserve every keyframe `current` in compose order, with UTF-8 text bytes and separators; infeasible mandatory input returns `error`, never `ranked` | `tests/protocol.rs::mandatory_reservation_and_infeasible_keyframes`; `results/*-output.jsonl` lines 4, 6 |
| `rank` optional traversal | Default skips nonfitting items; `stop_on_nonfit=true` stops at first nonfit while retaining the same stable class order | `tests/protocol.rs::diff_priority_and_stop_ablation_on_identical_requests`; `results/*-output.jsonl` lines 4–5 |
| `rank` byte accounting | Empty input, zero budget, exact budget/one byte under, UTF-8, embedded newline, oversized first item | `tests/protocol.rs::empty_zero_exact_utf8_and_newline_boundaries` |
| `respond` / `main` lifecycle | hello/ready, reset/prime/ok, rank/ranked or explicit error, unknown fields, missing fields, repeat and subprocess byte identity | `tests/protocol.rs::missing_fields_reset_repetition_and_identical_subprocess_bytes`; both direct input/output pairs |

Class order: keyframes first reserve all `current`, then `other → transient → gone → motion`; diffs `other → transient → gone → current → motion`. Original index order is stable within each class. Neither mode reads text meaning, focus, frame content, application identity, oracle information, wall clock, files, or network. Manifest `inputs: []`; `stop_on_nonfit` is a boolean (default `false`). On keyframes the ablation never stops before reserving mandatory content.

## Reproduction and direct results

From repository root, with installed offline Rust dependencies:

```sh
cargo fmt --manifest-path entrants/rank/state-priority/Cargo.toml --check
cargo test --offline --manifest-path entrants/rank/state-priority/Cargo.toml
cargo test --offline --release --manifest-path entrants/rank/state-priority/Cargo.toml
cargo clippy --offline --manifest-path entrants/rank/state-priority/Cargo.toml --all-targets -- -D warnings
cargo build --offline --release --manifest-path entrants/rank/state-priority/Cargo.toml
cd entrants/rank/state-priority
./target/release/state-priority < results/skip-input.jsonl > results/skip-output.jsonl
./target/release/state-priority < results/stop-input.jsonl > results/stop-output.jsonl
./target/release/state-priority < results/skip-input.jsonl | cmp - results/skip-output.jsonl
./target/release/state-priority < results/stop-input.jsonl | cmp - results/stop-output.jsonl
```

The four protocol subprocess tests passed in both debug and release; release build, Clippy with warnings denied, formatting check, and two repeated release-process comparisons passed. The result JSONL inputs are identical except for the hello `stop_on_nonfit` parameter. Exact responses are stored in `results/skip-output.jsonl` and `results/stop-output.jsonl`. Direct result summary (counts are items; byte totals count kept UTF-8 text **plus one separator per pair of kept items**):

| Case, budget | Method | Kept indices | Kept counts (current, other, transient, gone, motion) | Dropped counts (current, other, transient, gone, motion) | Kept bytes |
|---|---|---|---|---|---:|
| Keyframe, 8 | skip | `[1,3,4]` | 2,1,0,0,0 | 0,1,1,0,1 | 8 = 3+2+1 text + 2 separators |
| Keyframe, 8 | stop | `[1,3]` | 2,0,0,0,0 | 0,2,1,0,1 | 6 = 3+2 text + 1 separator |
| Diff, 9 | skip | `[5,3,6,2]` | 0,1,2,1,0 | 1,1,0,1,1 | 9 = 1+3+1+1 text + 3 separators |
| Diff, 9 | stop | `[]` | 0,0,0,0,0 | 1,2,2,2,1 | 0 |
| Infeasible keyframe, 5 | both | explicit `error` | not a successful selection | not applicable | not applicable |

The diff skip result legally drops a `current` item (2 bytes), `gone` item (2 bytes), `motion` item (1 byte), and `other` item (10 bytes). The stop ablation drops **all** diff information after the 10-byte first `other` item fails to fit; skip continues to later fitting items. Keyframe skip drops optional 8-byte `other`, 1-byte `transient`, and 1-byte `motion`; stop also drops the later 1-byte `other`. These omissions are real agent-visible information loss despite legal indices/budget. The null prefix control would keep the first optional 8-byte item on this keyframe and miss mandatory `current` items; this direct external response does not repeat that failure. Null substitution has not been used to infer success.

Initial local test runs failed because the diff fixture's first 8-byte item **fit exactly** in budget 8, then because an expected four-item selection was counted as 8 rather than 9 bytes. The fixture was revised to a 10-byte first item with budget 9, and independent arithmetic now agrees with passing responses. No production failures were inferred from those fixture errors.

SHA-256 at release build (regenerate with `sha256sum`):

| File | SHA-256 |
|---|---|
| `Cargo.lock` | `35e7b00687212ec8cacf61d9162ac99ac320fbc8ce8bb8498e17c94fe667aa7c` |
| `entrant.json` | `084de9ea81c128f09cb41efa5e56ea5a338ce19440b64977af7488ebd9078509` |
| `src/main.rs` | `aec29f8d9e0830bd79361693a67df331a8829b937e5db41da24002855604bc75` |
| `tests/protocol.rs` | `4663514af467e0a733e947c547e326727007f338b289eb7ea6f24c2e44145b09` |
| `target/release/state-priority` (untracked build artifact) | `9901d3664cfb433b25161a9748fd175860c83473f08f8e92e27bea5ab633d2a3` |
| `results/skip-input.jsonl` / `results/skip-output.jsonl` | `56393a009cd5b48e3e266bea16a9874ab31bab92d05ae5ff4248550c9ba6e7f4` / `c18dbad5fa72e78cc00a92ea63587d48b4df12b01e93e4d275deb8ea86ced5f8` |
| `results/stop-input.jsonl` / `results/stop-output.jsonl` | `2cb1ac66842530f6d99c4e24aa18deda40ee9c7f2e58ceb49e88d89a40eba63f` / `7ee25e92fe7fc93ae6013792c2eddddb818a0abca66eb775cdf06b7df1acaf8f` |

## Limits and pending shared cycle

Tests cover direct rank requests, not full watch composition/scoring, timing, memory limits, source isolation instrumentation, or adversarial corpus quality. The protocol says an error substitutes null rank; the infeasible mandatory case is intentionally an explicit violation rather than a false success. `rank` cannot emit an omission notice: agent-visible loss reporting belongs to composition/harness integration. The local test conditions use synthetic direct requests and release subprocesses, not scored recordings. Both separately authored team assessments of every result, common-evaluator comparison, decision rationale, and both-team resynchronization remain **open**. No winner or production default is selected.
