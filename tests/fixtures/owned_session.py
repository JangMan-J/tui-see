#!/usr/bin/env python3
"""Small raw terminal target for owned-session MCP integration checks."""

import os
import select
import sys
import time
import tty


tty.setraw(0)
row, col = 3, 3
direction = (0, 1)
commits = 0
turns = 0
automatic = "--automatic" in sys.argv
regional = "--regional" in sys.argv
next_tick = time.monotonic() + 0.2
pending = b""


def draw():
    lines = ["┌─────────────┐"]
    for r in range(1, 6):
        interior = "".join("\x1b[43mX\x1b[0m" if (r, c) == (row, col)
                           else chr(64 + c) if regional and r in (1, 5) else " "
                           for c in range(1, 14))
        lines.append("│" + interior + "│")
    lines += ["└─────────────┘", f"READY commits:{commits} turns:{turns}"]
    os.write(1, ("\x1b[?25l\x1b[H" + "\r\n".join(lines) + "\x1b[K").encode())


os.write(1, b"\x1b[2J")
draw()
while True:
    ready, _, _ = select.select([0], [], [], max(0, next_tick - time.monotonic()) if automatic else None)
    if ready:
        data = os.read(0, 4096)
        if not data:
            break
        pending += data
        while pending:
            if pending.startswith(b"\x1b") and len(pending) < 3:
                break
            token, pending = (pending[:3], pending[3:]) if pending.startswith(b"\x1b") else (pending[:1], pending[1:])
            arrows = {b"A": (-1, 0), b"B": (1, 0), b"C": (0, 1), b"D": (0, -1)}
            if len(token) == 3 and token[:2] in (b"\x1b[", b"\x1bO") and token[2:] in arrows:
                direction = arrows[token[2:]]
                turns += 1
                if not automatic:
                    row = min(5, max(1, row + direction[0]))
                    col = min(13, max(1, col + direction[1]))
            elif token in (b"\r", b"\n"):
                commits += 1
            elif token == b"q":
                sys.exit(0)
        draw()
    if automatic and time.monotonic() >= next_tick:
        row = min(5, max(1, row + direction[0]))
        col = min(13, max(1, col + direction[1]))
        next_tick = time.monotonic() + 0.2
        draw()
