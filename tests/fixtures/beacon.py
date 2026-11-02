#!/usr/bin/env python3
"""Watch fixture. Timeline from start (s): spinner every 0.08 throughout; 1.0 status RUN->RDY;
1.5 beacon K7Q2 for 0.04 then dots; 2.0 'kestrel' turns yellow (colour only); 2.5 nothing; 3.0 log line; then static
except the spinner. Exits on q.

Oracle: when JING_SIGHT_ORACLE names a file, every scripted event is appended there as one JSON line in the
spec-review-002 oracle format. Times are CLOCK_MONOTONIC ns minus JING_SIGHT_T0_NS (the recorder's zero;
default: this process's start), so they share the recorder's clock."""
import json, os, sys, time, select, tty, termios

out = sys.stdout
T0 = int(os.environ.get("JING_SIGHT_T0_NS") or time.monotonic_ns())
oracle = open(os.environ["JING_SIGHT_ORACLE"], "a", encoding="utf-8") if os.environ.get("JING_SIGHT_ORACLE") else None
def now(): return time.monotonic_ns() - T0
def event(**e):
    if oracle:
        oracle.write(json.dumps(e, ensure_ascii=False) + "\n"); oracle.flush()
def at(r, c, s): out.write(f"\x1b[{r + 1};{c + 1}H{s}")
fd = sys.stdin.fileno(); old = termios.tcgetattr(fd); tty.setcbreak(fd)
out.write("\x1b[?1049h\x1b[?25l\x1b[2J")
at(0, 0, "Jobs"); at(1, 0, "kestrel  RUN"); at(2, 0, "marlin   RUN"); at(4, 0, "beacon  ...."); at(6, 0, "log:")
out.flush()
frames = "⣾⣽⣻⢿"; t0 = time.monotonic(); i = 0; done = set()
event(id="spinner", kind="noise", at_t=now(), end_t=None, rect=[1, 14, 1, 14])
idle_from = None
try:
    while True:
        t = time.monotonic() - t0
        at(1, 14, frames[i % 4]); i += 1
        if t >= 1.0 and "rdy" not in done:
            event(id="status-rdy", kind="change", at_t=now(), rect=[1, 9, 1, 11], text="RDY", style=None)
            at(1, 9, "RDY"); done.add("rdy")
        if t >= 1.5 and "flash" not in done:
            start = now(); at(4, 8, "K7Q2"); out.flush(); time.sleep(0.04); at(4, 8, "...."); out.flush()
            event(id="flash", kind="transient", at_t=start, end_t=now(), rect=[4, 8, 4, 11], text="K7Q2"); done.add("flash")
        if t >= 2.0 and "colour" not in done:
            event(id="kestrel-yellow", kind="change", at_t=now(), rect=[1, 0, 1, 6], text=None, style={"fg": "#cdcd00"})
            at(1, 0, "\x1b[33mkestrel\x1b[0m"); done.add("colour")
        if t >= 2.3 and "idle-1" not in done:
            idle1 = now(); done.add("idle-1")
        if t >= 3.0 and "log" not in done:
            event(id="idle-1", kind="idle", at_t=idle1, end_t=now())
            event(id="log", kind="change", at_t=now(), rect=[7, 0, 7, 8], text="export ok", style=None)
            at(7, 0, "export ok"); done.add("log")
        if t >= 3.3 and idle_from is None:
            idle_from = now()
        out.flush()
        if select.select([sys.stdin], [], [], 0.08)[0] and sys.stdin.read(1) == "q":
            break
finally:
    if idle_from is not None:
        event(id="idle-2", kind="idle", at_t=idle_from, end_t=now())
    out.write("\x1b[?25h\x1b[?1049l"); out.flush(); termios.tcsetattr(fd, termios.TCSADRAIN, old)
