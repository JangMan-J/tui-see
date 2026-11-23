"""Protocol 2 quiet-window decide entrant; Python standard library only."""

import json
import sys

MS = 1_000_000
HARD_CAP_NS = 5_000 * MS


class Quiet:
    def respond(self, request):
        kind = request["type"]
        if kind == "hello":
            params = request["params"]
            self.quiet_ms = params.get("quiet_ms", 250)
            self.cap_ms = params.get("cap_ms", 0)
            self.floor_ns = request["limits"].get("min_delivery_ms", 200) * MS
            return {"type": "ready"}
        if kind in ("reset", "prime"):
            # Pending timestamps and the baseline belong to the harness.
            return {"type": "ok"}
        if kind != "decide":
            return {"type": "error", "message": "unsupported request type"}

        pending = request["pending"]
        if not (pending["cells"] > 0 or pending["transients"] > 0
                or request.get("animations_changed", False)):
            return {"type": "hold", "wake_t": None}

        now = request["t"]
        baseline = request["baseline_t"]
        last = pending["last_t"]
        # With only animation metadata, no significant change broke baseline quiet.
        quiet_t = (baseline if last is None else last) + self.quiet_ms * MS
        first = pending["first_t"]
        cap_t = None
        cap_reason = None
        if first is not None:
            # Deliver strictly before pending reaches five seconds, even at cap_ms=0.
            cap_t = first + HARD_CAP_NS - 1
            cap_reason = "protocol cap 5000 ms"
            if self.cap_ms > 0 and first + self.cap_ms * MS < cap_t:
                cap_t = first + self.cap_ms * MS
                cap_reason = f"cap {self.cap_ms} ms"

        deadline = min(quiet_t, cap_t) if cap_t is not None else quiet_t
        wake_t = max(baseline + self.floor_ns, deadline)
        if now < wake_t:
            return {"type": "hold", "wake_t": wake_t}
        if cap_t is not None and now >= cap_t:
            return {"type": "deliver", "settled": False, "reason": cap_reason}
        return {"type": "deliver", "settled": True,
                "reason": f"quiet {self.quiet_ms} ms"}


def main():
    entrant = Quiet()
    for line in sys.stdin:
        response = entrant.respond(json.loads(line))
        print(json.dumps(response, separators=(",", ":")), flush=True)


if __name__ == "__main__":
    main()
