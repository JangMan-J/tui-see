#!/usr/bin/env python3
"""separate/periodicity: suppress cells whose change intervals are regular. See NOTES.md."""
import json
import sys
from collections import deque

MIN_CHANGES = 4
TOLERANCE = 0.25
ACTIVE_FACTOR = 3  # an animation is reported until 3 mean intervals pass with no change


class Cell:
    __slots__ = ("times", "seen", "revisited", "regular", "since_t", "broken", "mean")

    def __init__(self):
        self.times = deque(maxlen=MIN_CHANGES + 1)
        self.seen = set()
        self.revisited = False
        self.regular = False
        self.since_t = None
        self.broken = False  # last change was a never-seen state on an established vocabulary
        self.mean = 0.0


class State:
    def __init__(self):
        self.cols = self.rows = 0
        self.prev = None  # rows x cols grid of hashable cell states
        self.cells = {}
        self.active = set()
        self.styles = {}

    def clear(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.prev = None
        self.cells = {}
        self.active = set()

    def grid(self, frame):
        out = []
        table = [(s.get("fg"), s.get("bg"), s.get("bold"), s.get("dim"), s.get("underline"))
                 for s in frame["style_table"]]
        for r, row in enumerate(frame["cells"]):
            states = [None] * len(row)
            for start, length, idx in frame["styles"][r]:
                st = table[idx]
                for c in range(start, min(start + length, len(row))):
                    states[c] = (row[c], st)
            out.append(states)
        return out


S = State()


def rects(cells):
    """Row runs of adjacent cells, then vertically identical spans merged. cells: dict (r,c)->payload."""
    runs = []
    for r in sorted({r for r, _ in cells}):
        cs = sorted(c for rr, c in cells if rr == r)
        a = b = cs[0]
        for c in cs[1:]:
            if c == b + 1:
                b = c
            else:
                runs.append([r, a, r, b])
                a = b = c
        runs.append([r, a, r, b])
    runs.sort(key=lambda x: (x[1], x[3], x[0]))
    merged = []
    for run in runs:
        for m in merged:
            if m[1] == run[1] and m[3] == run[3] and m[2] + 1 == run[0]:
                m[2] = run[2]
                break
        else:
            merged.append(list(run))
    merged.sort()
    return merged


def cells_in(rect):
    r0, c0, r1, c1 = rect
    return [(r, c) for r in range(r0, r1 + 1) for c in range(c0, c1 + 1)]


def is_regular(times):
    if len(times) < MIN_CHANGES + 1:
        return False, 0.0
    ts = list(times)
    iv = [b - a for a, b in zip(ts, ts[1:])]
    mean = sum(iv) / len(iv)
    if mean <= 0:
        return False, 0.0
    return all(abs(x - mean) <= TOLERANCE * mean for x in iv), mean


def animations(t):
    drop = []
    groups = {}
    for key in sorted(S.active):
        cell = S.cells[key]
        if cell.broken or not cell.regular or t - cell.times[-1] > ACTIVE_FACTOR * cell.mean:
            drop.append(key)
        else:
            groups[key] = cell
    S.active.difference_update(drop)
    out = []
    for rect in rects(groups):
        cs = [groups[k] for k in cells_in(rect) if k in groups]
        rate = sum(1e9 / c.mean for c in cs) / len(cs)
        out.append({"rect": rect, "rate_hz": round(rate, 3), "since_t": min(c.since_t for c in cs)})
    return out


def separate(req):
    frame = req["frame"]
    t = frame["t"]
    cur = S.grid(frame)
    prev = S.prev if S.prev is not None else cur
    changed = set()
    for ch in req.get("changes", []):
        changed.update(cells_in(ch["rect"]))
    sig, sup = set(), set()
    for key in sorted(changed):
        r, c = key
        new, old = cur[r][c], prev[r][c]
        cell = S.cells.get(key)
        if new == old:
            # reported by detect but identical in this entrant's view: no timing event
            (sup if key in S.active else sig).add(key)
            continue
        if cell is None:
            cell = S.cells[key] = Cell()
            cell.seen.add(old)
        cell.times.append(t)
        was_regular = cell.regular
        cell.regular, cell.mean = is_regular(cell.times)
        novel = new not in cell.seen
        cell.broken = False
        if cell.regular and not (novel and cell.revisited):
            if not was_regular or cell.since_t is None:
                cell.since_t = cell.times[0]
            sup.add(key)
            S.active.add(key)
        else:
            if cell.regular:
                cell.broken = True
            sig.add(key)
        if not novel:
            cell.revisited = True
        cell.seen.add(new)
    S.prev = cur
    # a regular cell whose latest change was not suppressed is not an animation
    for key in sig:
        S.active.discard(key)
    return {
        "type": "separated", "seq": frame["seq"],
        "significant": rects({k: 1 for k in sig}) if sig else [],
        "suppressed": [{"rect": r, "label": "periodic"} for r in rects({k: 1 for k in sup})] if sup else [],
        "animations": animations(t),
    }


def main():
    global MIN_CHANGES, TOLERANCE
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        req = json.loads(line)
        kind = req.get("type")
        if kind == "hello":
            p = req.get("params") or {}
            MIN_CHANGES = max(2, min(100, int(p.get("min_changes", MIN_CHANGES))))
            TOLERANCE = max(0.0, min(1.0, float(p.get("tolerance", TOLERANCE))))
            S.clear(req.get("cols", 0), req.get("rows", 0))
            resp = {"type": "ready"}
        elif kind == "reset":
            S.clear(req.get("cols", S.cols), req.get("rows", S.rows))
            resp = {"type": "ok"}
        elif kind == "prime":
            S.prev = S.grid(req["frame"])
            resp = {"type": "ok"}
        elif kind == "separate":
            resp = separate(req)
        else:
            resp = {"type": "error", "message": "unknown request type"}
        sys.stdout.write(json.dumps(resp, separators=(",", ":"), ensure_ascii=False) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
