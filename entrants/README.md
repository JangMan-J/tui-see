# Optional external entrants

These 13 subprocess implementations can be selected with `--entrants entrants`
and `--combo` from the project root. The Python entrants need Python 3. Build
the eight Rust entrants with:

```sh
./scripts/build-entrants.sh
```

The script works from any directory and places each executable in its own
`target/release/`, as required by its `entrant.json`. It uses the checked-in
lockfiles. These are independent crates; the `objects` crate's tests also use
the Tuisee library in the project root.

The slot implementations are:

| Slot | Entrants |
| --- | --- |
| Separate | `looping`, `periodicity`, `recurrence` |
| Decide | `adaptive`, `interval`, `quiet`, `trigger` |
| Refresh | `cadence`, `density` |
| Compose | `objects`, `rows` |
| Rank | `keep-order`, `state-priority` |

Source, manifests, tests, and implementation notes are retained. Historical
reports, generated results, build output, and the old `objects/reproduce.sh`
are omitted. The notes preserve historical observations and may refer to
those omitted artifacts or the old experiment workspace.

Direct protocol tests are self-contained. The object composer's tests reuse
the root `tests/data/corpus/` and include the required object-enriched and
boundary fixtures in `compose/objects/tests/data/`. Generated test reports
are ignored by Git. Run an individual Rust entrant's tests with, for example:

```sh
cargo test --locked --manifest-path entrants/compose/objects/Cargo.toml
python3 entrants/compose/rows/tests/protocol.py
python3 entrants/rank/keep-order/tests/protocol.py
```

References to `mock/mock_harness.py` or old result files in implementation
notes describe historical checks, not additional build dependencies.
