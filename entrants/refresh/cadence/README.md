# cadence (refresh experiment)

External Rust entrant for protocol 2, specification v4.2, slot `refresh`.
This is Team A's time/count approach, not a selected product default.
The independently owned density approach and built-in null are comparison arms.

## Build and run

From the workspace root:

```sh
cargo build --offline --release --manifest-path entrants/refresh/cadence/Cargo.toml
cargo test --offline --release --manifest-path entrants/refresh/cadence/Cargo.toml
```

The manifest executes `./target/release/cadence` from this directory. Build before
loading the entrant. `Cargo.lock` pins the standard serde_json dependency tree.
There are no weights, network calls, runtime clock reads, file writes, or children.

```sh
tuisee/target/debug/tuisee run --frames corpus/beacon.frames.ndjson \
  --entrants entrants --combo 'detect=exact decide=interval refresh=cadence'
```

## Contract

- `hello` loads configuration and returns `ready`.
- `reset` (including `closed`) and `prime` return `ok`; configuration persists.
- Each `refresh` returns a boolean from that request alone:
  `(period_ms > 0 && since_keyframe_ns >= period_ms * 1000000) ||
  (every_n > 0 && deliveries_since_keyframe >= every_n)`.
- `period_ms`: experimental default 2000, integer range 0–30000.
- `every_n`: experimental default 4, integer range 0–1000.
- Zero disables its axis. Both zero means diff whenever asked.
- Count 4 means four **completed diffs**, then a keyframe at the next request.
- Unknown fields are ignored. No dimensions, density, settlement, contents, or
  source-specific data affect the result. Both `cells` and `image` are declared;
  `inputs` is empty. Image/live requests were tested synthetically, not through a
  live image source.
- Every input line yields one flushed JSON response line. Unsupported request
  types, malformed JSON, or unusable numeric inputs yield protocol `error`.
  EOF exits. No local delivery history is accumulated.

The harness bypasses this entrant on forced keyframes. Null refresh is built in,
not a third external entrant. Null compose still emits full rows on diffs, so
these experiments do not establish compact-diff quality or a byte-saving winner.

## Function-to-experiment map

| Function/method | Evidence cases | Comparison/ownership |
|---|---|---|
| Refresh time threshold | R3/R4 and adjacent nanoseconds; overrides; maximum | Team A cadence versus Team B density (ignores time) |
| Refresh completed-count threshold | R0–R2; 0–5 counts; overrides; maximum | Cadence versus density (ignores count) |
| Disabled axes | R12; each axis disabled independently; both disabled at u64 maximum inputs | Cadence zero rules; density tested separately |
| Independence from density/grid/settlement | R5–R11; cells/image and replay/live request parity | Cadence stays diff on young/sparse-count requests; density has distinct triggers |
| Lifecycle/protocol plumbing | hello/reset/prime/closed, unknown fields, EOF, repeated requests and complete response-byte equality | Shared protocol obligations, not a new refresh method |
| Forced bypass and counter reset | R14/R15 synthetic start/gap/resize/closed; four diffs then keyframe | Harness invariant; null control included |
| Real replay integration | beacon and spinner-ends, fixed exact/interval pin, repeated reports and gauntlet fingerprints | No compose/rank change; no winner/default selection |

R13 concerns density's `wide_frac_millis`, which cadence does not declare.
Explicit `Engine::request_keyframe` is reserved for a later engine-level test;
there is no current CLI flag for it.

Reproducible evidence and phase handoff:
`verification/team-a/refresh-cadence/README.md` and `result.json` (workspace-relative).
