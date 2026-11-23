#!/usr/bin/env python3
"""Protocol 2 recurrence separator; standard library only, no filesystem I/O."""

import json
import sys
from collections import Counter, deque


def cell_states(frame):
    """Style indices are frame-local: compare their resolved values instead."""
    styles = [tuple(style.get(k, False) for k in
                    ("fg", "bg", "bold", "dim", "underline"))
              for style in frame["style_table"]]
    states = []
    for row, runs in zip(frame["cells"], frame["styles"]):
        for start, length, index in runs:
            states.extend((row[c], styles[index])
                          for c in range(start, start + length))
    return states


def rectangles(cells, cols):
    """Merge horizontal runs, then equal spans on consecutive rows; no holes."""
    by_row = {}
    for index in sorted(cells):
        r, c = divmod(index, cols)
        by_row.setdefault(r, []).append(c)
    result = []
    previous = {}
    for r, columns in by_row.items():
        spans = []
        start = end = columns[0]
        for c in columns[1:]:
            if c == end + 1:
                end = c
            else:
                spans.append((start, end))
                start = end = c
        spans.append((start, end))
        current = {}
        for start, end in spans:
            rect = previous.get((start, end))
            if rect is not None and rect[2] == r - 1:
                rect[2] = r
            else:
                rect = [r, start, r, end]
                result.append(rect)
            current[start, end] = rect
        previous = current
    return result


class Recurrence:
    def __init__(self):
        self.n = 3
        self.window_ns = 2_000_000_000
        self.previous = []
        # Each event holds (transition time, departed state). A departed state
        # was visible up to that transition, even if it began before the window.
        self.history = {}

    def answer(self, request):
        kind = request["type"]
        if kind == "hello":
            params = request.get("params", {})
            self.n = params.get("n", 3)
            self.window_ns = params.get("window_ms", 2000) * 1_000_000
            self.previous = []
            self.history.clear()
            return {"type": "ready"}
        if kind == "reset":
            self.previous = []
            self.history.clear()
            return {"type": "ok"}
        if kind == "prime":
            self.previous = cell_states(request["frame"])
            self.history.clear()
            return {"type": "ok"}
        if kind != "separate":
            return {"type": "error", "message": "Unsupported request type"}

        frame = request["frame"]
        t, cols = frame["t"], frame["cols"]
        cutoff = t - self.window_ns
        states = cell_states(frame)
        changed = set()
        for change in request["changes"]:
            r0, c0, r1, c1 = change["rect"]
            for r in range(r0, r1 + 1):
                changed.update(range(r * cols + c0, r * cols + c1 + 1))

        # Expire even histories for cells not in this request's change union.
        for index in list(self.history):
            events, seen = self.history[index]
            while events and events[0][0] <= cutoff:
                _, state = events.popleft()
                seen[state] -= 1
                if not seen[state]:
                    del seen[state]
            if not events:
                del self.history[index]

        suppressed = {}
        for index, (old, new) in enumerate(zip(self.previous, states)):
            if old == new:
                continue
            if index not in self.history:
                self.history[index] = (deque(), Counter())
            events, seen = self.history[index]
            recurs = new in seen
            events.append((t, old))
            seen[old] += 1
            if index in changed and recurs and len(events) >= self.n:
                suppressed[index] = (len(events), events[0][0])
        self.previous = states

        suppressed_rects = rectangles(suppressed, cols)
        animations = []
        for rect in suppressed_rects:
            r0, c0, r1, c1 = rect
            values = [suppressed[r * cols + c]
                      for r in range(r0, r1 + 1)
                      for c in range(c0, c1 + 1)]
            # A region's rate is its mean per-cell transition frequency.
            animations.append({
                "rect": rect,
                "rate_hz": sum(count for count, _ in values) * 1_000_000_000
                           / (len(values) * self.window_ns),
                "since_t": min(since for _, since in values),
            })
        return {
            "type": "separated",
            "seq": frame["seq"],
            "significant": rectangles(changed - suppressed.keys(), cols),
            "suppressed": [{"rect": rect, "label": "recurrence"}
                           for rect in suppressed_rects],
            "animations": animations,
        }


def main():
    entrant = Recurrence()
    for line in sys.stdin:
        response = entrant.answer(json.loads(line))
        print(json.dumps(response, ensure_ascii=False, separators=(",", ":")),
              flush=True)


if __name__ == "__main__":
    main()
