# Exact grid observation and verified navigation

```
tuisee grid --session love --pane terminal_3 --json
tuisee act-at --session love --pane terminal_3 --row 7 --col 7 --key Enter
```

Coordinates are zero-based absolute terminal cells, not box-relative game coordinates.
`grid` emits JSON with pane/session, dimensions, snapshot, terminal cursor (null if
unreported), boxes with inclusive rectangles and exact interior rows/cell arrays,
and per-cell styled chip candidates with effective RGB foreground/background.
Spaces are retained; wide-character continuation cells are empty strings.
There is no stride assumption or domain solver.

`act-at` sends one arrow at a time and observes the live ANSI screen again.
Default deadline is 5000ms; unchanged positions are polled for at most 300ms
per step. Any positive movement on the commanded axis toward the target is
accepted, including two-column spacing. Optional `--step-row` / `--step-col`
require exact strides. Overshoot, wrong-axis movement, loss, ambiguity, clamp,
or timeout refuses without firing the final key. A refusal is JSON with
`stage`, `reason`, `from`, `at`, `target`, `steps`, and `key_fired: false`, and
CLI exit status is nonzero. Already-sent arrows are not rolled back.

Use `--from-row` and `--from-col` together to identify the initial chip when
multiple candidates exist. Subsequent observations use the previous verified
position and unique movement along the commanded ray. Candidates are visual
shapes, not proof of application semantics; ambiguous screens are refused.
Arrival receipts report `verified_arrival`; after an optional key, `stage` is
`backend-dispatched` and its effect remains `unknown`. This is sampled feedback,
not an atomic transaction with an independently updating application.

MCP exposes the same operations as `tui_grid` and `tui_act_at`; parameters use
underscores rather than CLI hyphens. MCP refusals have `isError: true` and
structured content. Input still rejects self, exited, absent and zero-size panes.

The Zellij backend and live subscriber prefer the executable at
`$HOME/.local/bin/zellij`, falling back to PATH only if it is not executable.
