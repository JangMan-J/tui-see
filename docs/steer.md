# Bounded steering

`tuisee steer --pane terminal_3 --session love --row 24 --col 35 --avoid-glyph x --safe-hold --timeout-ms 5000`

`steer` is opt-in input, not an observer. MCP exposes the same operation as `tui_steer` (`avoid_glyph` is an array). Coordinates are zero-based. Row and column must be supplied together. Without a target, `--safe-hold` is required. The timeout is 1–60000 ms.

The operation requires exactly one active chip and an enclosing box. It uses the Eye tracker, checks box borders and supplied avoid glyphs, and dispatches one arrow per observed position change. It tries row then column when both reduce Manhattan distance, using an unblocked axis; it does not search around obstacles or select targets.

At arrival, safe hold continues observing until the deadline or a guard fires. It also works without a target. With nonzero observed displacement (or retained velocity across stationary sub-tick polls), a wall distance at most one or a blocked next heading cell triggers **one** perpendicular turn into an unblocked interior neighbor, then returns. Callers must keep controlling a continuously moving application after return. This is not a persistent background safety service. Polling and dispatch latency can miss movement; no collision-free guarantee is made.

Receipts include `stage`, `reason`, `steps`, and `key_fired`. Each dispatched step records the key, source position, and `target_axis`, `wall_guard`, or `avoid_guard` reason. Refusal before dispatch has `key_fired: false`; refusal after earlier actions retains those actions and reports true. Dispatch effect is unknown until separately observed.

Eye `markers` now carry `state: active|occluded`. Occluded entries retain the overwritten identity for one observation only, with `occluded_by` and `by_glyph`; consumers selecting visible targets must filter for active state. Appearance is not identity: predicted position outranks color, and `appearance_change` reports previous colors. Stateful observations report `dt_ms`. `delta` remains per-poll displacement. Markers and chips retain the last nonzero `velocity`, its `velocity_step_dt_ms`, and accumulated `velocity_age_ms`. `wall_dist.along_velocity` remains available on stationary polls; `time_to_wall_ms` then uses that ray and retained step duration (null without positive step duration). These are observed displacement estimates, not game-clock speed measurements.

Safe hold uses retained velocity only when delta is zero. `--max-stale-ms` (MCP `max_stale_ms`, default 5000) bounds its age: older headings refuse with `reason: "stale_velocity"` before guard dispatch. The strict boundary allows age equal to the limit. Unknown/zero headings still cannot trigger a guard.

**One eye consumer owns a pane during a run.** Every `grid`/`observe`, including steer polling, advances the same saved per-pane baseline. Do not run competing observers.
