"""Protocol 2 fixed-interval decide entrant; standard library only."""

import json
import sys


def decide(request, ms):
    pending = request["pending"]
    allowed = (
        pending["cells"] > 0
        or pending["transients"] > 0
        or request["animations_changed"]
    )
    if not allowed:
        return {"type": "hold", "wake_t": None}

    t = request["t"]
    due = request["baseline_t"] + ms * 1_000_000
    if t < due:
        return {"type": "hold", "wake_t": max(due, t + 1)}

    frames = request["recent_frames_t"]
    changes = request["recent_changes_t"]
    # At a wake, the latest frame is still the last received frame, not t.
    # Equal timestamps conservatively count as a significant latest frame.
    settled = bool(frames) and (not changes or changes[-1] < frames[-1])
    return {"type": "deliver", "settled": settled, "reason": f"interval {ms} ms"}


def main():
    ms = 200
    for line in sys.stdin.buffer:
        request = json.loads(line)
        kind = request["type"]
        if kind == "hello":
            ms = request["params"].get("ms", 200)
            response = {"type": "ready"}
        elif kind in ("reset", "prime"):
            # All scheduling and change history comes from each decide request.
            response = {"type": "ok"}
        elif kind == "decide":
            response = decide(request, ms)
        else:
            response = {"type": "error", "message": "Unsupported request type"}
        print(json.dumps(response, separators=(",", ":")), flush=True)


if __name__ == "__main__":
    main()
