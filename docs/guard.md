# Persistent guard

`jing-sight guard --pane terminal_3 --session love --avoid-glyph '^'` opts into a detached mechanical wall/avoid reflex. It never selects targets or searches paths.

- Defaults: `--ttl-ms 60000` (1–300000), `--max-actions 64` (1–512), `--max-stale-ms 5000`.
- `--status` reads the receipt and checks PID liveness without consuming the eye stream. `--stop` disarms and returns the final action log. Neither requires a still-open pane.
- Runtime receipts are `$XDG_RUNTIME_DIR/jing/sight/guard-<session>-<pane>.json`; unsafe filename bytes use `~hh` escaping. Without XDG, the runtime root is `/run/user/<uid>/jing/sight`.
- The worker polls every 40 ms, logs each dispatched perpendicular turn, and suppresses another turn until motion on its new axis or 250 ms. Dispatch is not proof that the application accepted a key.
- TTL, action budget, missing/ambiguous chips, stale retained velocity, blocked turns and closed panes terminate protection. Check status; a guard is not an indefinite safety guarantee.
- Arming replaces the previous guard under a per-pane control lock. `steer` stops an existing guard and owns that lock throughout foreground steering. `steer --safe-hold` arms a new standing guard immediately on arrival (or immediately when no target is given), returning `guard_armed` and `guard_pid`. Without safe-hold, foreground steering leaves protection disarmed.
- MCP `guard` accepts the same public options (`avoid_glyph` is an array); `status` and `stop` are mutually exclusive. The daemon switch is internal CLI-only.

The guard owns the pane's eye baseline while armed. Do not run independent `grid` consumers or manual input controllers concurrently. Use `--status` for observation of the running reflex. Foreground `steer` explicitly transfers ownership; unrelated input tools do not.
