#!/usr/bin/env python3
"""tuisee watch `separate` entrant `looping` (protocol 2).

Suppresses changed cells whose region change set repeats a change set seen within `window_ms`.
Definitions are in NOTES.md. Python 3 standard library only; reads stdin, writes stdout.
"""
import json
import sys
from collections import deque

MS = 1_000_000


class Looping:
    def __init__(self, window_ms):
        self.window_ns = window_ms * MS
        self.reset()

    def reset(self):
        self.history = deque()   # (t, [keys]) oldest first
        self.seen = {}           # key -> latest t it was produced
        self.looping = {}        # (r, c) -> [since_t, last_suppressed_t]
        self.change_t = {}       # (r, c) -> deque of change times within the window
        self.last_key = {}       # (r, c) -> change set of the latest region that contained the cell
        self.style_ids = {}      # canonical style JSON -> small int, in order of first appearance

    def _prune(self, t):
        lo = t - self.window_ns
        while self.history and self.history[0][0] < lo:
            old_t, keys = self.history.popleft()
            for k in keys:
                if self.seen.get(k) == old_t:
                    del self.seen[k]
        for cell in [c for c, (_, last) in self.looping.items() if last < lo]:
            del self.looping[cell]

    def separate(self, frame, changes):
        t = frame["t"]
        cols = frame["cols"]
        cells = frame["cells"]
        sid = [self._style_id(st) for st in frame["style_table"]]

        changed_cols = {}  # row -> set of changed columns
        for ch in changes:
            r0, c0, r1, c1 = ch["rect"]
            span = range(c0, c1 + 1)
            for r in range(r0, r1 + 1):
                changed_cols.setdefault(r, set()).update(span)

        self._prune(t)

        # Segments: per row, changed cells joined by horizontal adjacency or a shared word.
        # Each segment is [row, members(sorted cols), lo, hi] with [lo, hi] its contiguous extent.
        segs = []
        row_index = {}  # row -> {col: segment index} for member cells
        for r in sorted(changed_cols):
            row = cells[r]
            index = row_index[r] = {}
            cur = None
            for c in sorted(changed_cols[r]):
                if row[c] == " ":
                    a = b = c
                else:
                    a = c
                    while a > 0 and row[a - 1] != " ":
                        a -= 1
                    b = c
                    while b < cols - 1 and row[b + 1] != " ":
                        b += 1
                if cur is not None and (c <= cur[3] or c == cur[1][-1] + 1):
                    cur[1].append(c)
                    cur[3] = max(cur[3], b)
                else:
                    cur = [r, [c], a, b]
                    segs.append(cur)
                index[c] = len(segs) - 1

        # Regions: segments joined when member cells on adjacent rows are 8-adjacent.
        parent = list(range(len(segs)))

        def find(x):
            while parent[x] != x:
                parent[x] = parent[parent[x]]
                x = parent[x]
            return x

        for i, (r, members, _, _) in enumerate(segs):
            above = row_index.get(r - 1)
            if not above:
                continue
            for c in members:
                for cc in (c - 1, c, c + 1):
                    j = above.get(cc)
                    if j is not None:
                        a, b = find(i), find(j)
                        if a != b:
                            parent[max(a, b)] = min(a, b)

        regions = {}
        for i in range(len(segs)):
            regions.setdefault(find(i), []).append(i)

        style_rows = {}
        significant, suppressed, keys = [], [], []
        for root in sorted(regions):
            # Canonical change set: maximal row runs of the extent with their glyphs and style ids.
            runs = []
            for i in regions[root]:
                r, _, lo, hi = segs[i]
                if runs and runs[-1][0] == r and runs[-1][2] == lo - 1:
                    runs[-1][2] = hi
                else:
                    runs.append([r, lo, hi])
            parts = []
            for r, lo, hi in runs:
                srow = style_rows.get(r)
                if srow is None:
                    srow = style_rows[r] = []
                    for _, length, idx in frame["styles"][r]:
                        srow.extend([sid[idx]] * length)
                parts.append((r, lo, hi, tuple(cells[r][lo:hi + 1]), tuple(srow[lo:hi + 1])))
            cset = frozenset(parts)
            members = [(segs[i][0], c) for i in regions[root] for c in segs[i][1]]
            key = (frozenset(self.last_key.get(cell) for cell in members), cset)
            keys.append(key)
            (suppressed if key in self.seen else significant).extend(members)
            for cell in members:
                self.last_key[cell] = cset

        self.history.append((t, keys))
        for k in keys:
            self.seen[k] = t

        lo_t = t - self.window_ns
        for r, cs in changed_cols.items():
            for c in cs:
                q = self.change_t.get((r, c))
                if q is None:
                    q = self.change_t[(r, c)] = deque()
                q.append(t)
                while q[0] < lo_t:
                    q.popleft()
        for cell in significant:
            self.looping.pop(cell, None)
        for cell in suppressed:
            ent = self.looping.get(cell)
            if ent is None:
                self.looping[cell] = [t, t]
            else:
                ent[1] = t

        animations = []
        for run in row_runs(self.looping):
            r, c0, _, c1 = run
            run_cells = [(r, c) for c in range(c0, c1 + 1)]
            since = min(self.looping[x][0] for x in run_cells)
            times = sorted(u for u in set().union(*(self.change_t[x] for x in run_cells)) if u >= lo_t)
            rate = None
            if len(times) >= 2 and times[-1] > times[0]:
                rate = round((len(times) - 1) * 1e9 / (times[-1] - times[0]), 3)
            animations.append({"rect": run, "rate_hz": rate, "since_t": since})

        return {"type": "separated", "seq": frame["seq"],
                "significant": row_runs(significant),
                "suppressed": [{"rect": r, "label": "looping"} for r in row_runs(suppressed)],
                "animations": animations}

    def _style_id(self, st):
        k = json.dumps(st, sort_keys=True, separators=(",", ":"))
        i = self.style_ids.get(k)
        if i is None:
            i = self.style_ids[k] = len(self.style_ids)
        return i


def row_runs(cells):
    out = []
    for r, c in sorted(cells):
        if out and out[-1][0] == r and out[-1][3] == c - 1:
            out[-1][3] = c
        else:
            out.append([r, c, r, c])
    return out


def main():
    ent = None
    out = sys.stdout
    for line in sys.stdin:
        if not line.strip():
            continue
        try:
            msg = json.loads(line)
            kind = msg.get("type")
            if kind == "hello":
                ent = Looping(int(msg.get("params", {}).get("window_ms", 2000)))
                resp = {"type": "ready"}
            elif kind == "reset":
                ent.reset()
                resp = {"type": "ok"}
            elif kind == "prime":
                resp = {"type": "ok"}
            elif kind == "separate":
                resp = ent.separate(msg["frame"], msg.get("changes", []))
            else:
                resp = {"type": "error", "message": f"unsupported request type {kind!r}"}
        except Exception as ex:  # one line per request, always
            resp = {"type": "error", "message": f"{type(ex).__name__}: {ex}"[:200]}
        out.write(json.dumps(resp, ensure_ascii=False, separators=(",", ":")) + "\n")
        out.flush()


if __name__ == "__main__":
    main()
