# rank / keep-order — Wave 1 candidate, not a default

Contract: `tuisee/docs/entrant-spec.md` protocol 2 §§3, 4.4, 6.6, 7–8; frozen `verification/two-team/rank-common.md` and `rank-keep-order.md`. Owner: Team B / Sol implementer. No competing rank implementation was read. Sources are `cells` and `image`; no optional frame inputs, parameters, randomness, clock, network, or persistent state. The program reads one JSON line per request and emits one JSON line per response; unknown fields are ignored. `hello` → `ready`, `reset`/`prime` → `ok`, `rank` → `ranked`, and infeasible keyframe mandatory content → explicit `error` (harness substitutes null on error, so this is not a successful rank).

## Function → comparison mapping

| Function | Approach and discriminating comparison | Tests/results |
|---|---|---|
| `add_cost` | UTF-8 text byte length + one separator only after an already selected item; compare exact and one-byte-under budgets, newline-in-text, empty text, UTF-8 | `tests/protocol.py::test_boundary_cases_and_state_losses`; `results/direct-process.log` |
| `rank` | Diff longest original-order prefix, stopping at first rejection (even if later content fits). Keyframe reserves all `current` items and their separators first, then admits the optional original-order prefix, returning indices in original order. Compare with ordinary prefix control, which incorrectly drops `current` content behind an oversized optional item | `test_boundary_cases_and_state_losses`, `test_keyframe_required_reservation_beats_ordinary_prefix_control`, `test_required_one_under_is_explicit_error_not_ranked`; direct result. `results/gauntlet/` is an unpinned integration smoke only, not comparative evidence |
| `respond` / `main` | Protocol lifecycle and JSON line framing; repeat requests/reset and compare raw stdout across fresh process reruns | `test_reset_prime_repeat_and_byte_identical_process_rerun`; direct result and unpinned gauntlet smoke determinism |

For every direct boundary case, `results/direct-process.log` lists independent expected/observed indices, UTF-8 item bytes including separators, and retained/dropped item counts **by state**. Highlights: a diff at 7 bytes retains `[0,1]` and at 6 retains `[0]` (dropping one `current`); a 7-byte keyframe with interleaved optional/mandatory content retains `[0,2,4]` (`current` 2/0 kept/dropped, `gone` 1/0, `motion` 0/1, `transient` 0/1). A mandatory 7-byte keyframe with budget 6 returns `error`, not `ranked`. With a 9-byte optional first item and a 7-byte budget, an ordinary prefix returns `[]` (invalid: required `[1,2]` lost); this entrant returns `[1,2]` directly, before any harness fallback. Diff omissions are legal but lose information.

## Reproduce / evidence

Run from the repository root (Rust 1.99.0, Python 3.14.7; cached serde_json 1.0.154):

```sh
cargo fmt --manifest-path entrants/rank/keep-order/Cargo.toml --check
cargo build --release --offline --manifest-path entrants/rank/keep-order/Cargo.toml
python3 entrants/rank/keep-order/tests/protocol.py
# Historical smoke command: existing, unpinned tuisee and compose/refresh binaries:
tuisee/target/debug/tuisee gauntlet --recordings corpus --entrants entrants \
  --combos 'detect=exact compose=rows refresh=density rank=keep-order' --jobs 2 \
  --out entrants/rank/keep-order/results/gauntlet
```

`results/build.log`, `results/fmt.log`, `results/direct-process.log`, `results/gauntlet.stdout`, `results/gauntlet.stderr`, `results/gauntlet/report.json`, and `results/gauntlet/scoreboard.md` are the result artifacts. Formatting passed, release build passed, four direct process tests passed (12 table cases plus lifecycle/error/control assertions). The historical integration **smoke** reported two runs each for seven development recordings, deterministic output, zero violations, and 126 deliveries total. Their individual delivery counts were beacon 23, beacon-live 23, idle 20, multi-phase 4, progress 26, scroll-log 20, spinner-ends 10; reports show `rank` name `keep-order` and nonzero request counts. This smoke used compose/refresh candidates while other workers still owned them, plus a known defective k-2 detection harness. Exact run-time engine/source/compose/refresh binary hashes were not captured; dependency builds were unpinned. It did **not** put rank under budget pressure (composed items equalled kept items). Preserve its raw results as a wiring observation only, **not frozen comparative evidence** or proof of rank usefulness; the direct protocol cases verify selection before fallback. Other slot choices explain coverage/misses and must not be attributed to rank in isolation.

SHA-256 of recorded files (reproduce with `sha256sum`; source/binary hashes are current snapshots, **not proof of smoke run-time inputs**):

- `src/main.rs`: `75fecec31b50ecee106ebaf73f184fc1c7931d7d182707916f74a399c3c7339f`
- `tests/protocol.py`: `546bdee4a7e5f19834283074e0633324521a481dec418c0d1e72021706ff8c35`
- `target/release/keep-order`: `0646f4e1f708562aceca0958ed8b809b33faca9cfb464f37190def5a9bd1734e`
- `results/direct-process.log`: `9464b4dc650ce0480cb93ba64b4733d819fb65bbfffd876917beb461334cad27`
- `results/gauntlet/report.json`: `a49fa23676721e8b8b4a6e9cb1dab3898a9fcba026715a0d4793e9935718e955`
- `results/gauntlet/scoreboard.md`: `8eab06291c563c10c505b07fb7679ae776a4fc74fc9bfece1e72fe4fcddefb5c`

## Limits and pending synchronized assessment

The production rank response contains only indices: dropped-item notices cannot be put into agent-visible output here; composition/harness integration must supply them. Ordinary prefix intentionally leaves fitting later optional content out and treats compose order as given rather than usefulness. The unpinned smoke did not pressure the budget or compare the independent rank candidate. This is a Team B implementation/result record, **not** two lead assessments or a winner decision. After candidate freeze, both leads must assess each result separately and run the common pressure suite under pinned conditions; both teams must then document any decision with its rationale and acknowledge resynchronization before integration or a default selection. No default was selected.
