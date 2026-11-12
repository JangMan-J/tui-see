#!/usr/bin/env python3
"""Throwaway TUI for the session-watch live test: waits for $JING_TRIGGER, spins a spinner for a
second, then draws a modal ("permission": a Claude-style boxed numbered dialog; "picker": an
unnumbered arrow picker), records the CLOCK_MONOTONIC draw time in $JING_DRAWN_DIR/<mode>, and
answers Up/Down/Enter like the real thing ("chose: <label>")."""
import os, sys, time, tty

mode = sys.argv[1]
trigger = os.environ["JING_TRIGGER"]
drawn_dir = os.environ["JING_DRAWN_DIR"]
out = sys.stdout

if mode == "permission":
    title, prompt = "Bash command", "Do you want to proceed?"
    options = ["Yes", "Yes, and don't ask again for rm commands", "No, and tell Claude what to do differently (esc)"]
else:
    title, prompt = "Deploy target", "Where should this deploy go?"
    options = ["Alpha cluster", "Beta cluster", "Gamma cluster"]


def draw(sel):
    w = 60
    lines = []
    if mode == "permission":
        lines.append("╭" + "─" * (w - 2) + "╮")
        body = [title, "", "  rm -rf build", "", prompt]
        body += [("❯ " if i == sel else "  ") + f"{i + 1}. {o}" for i, o in enumerate(options)]
        lines += ["│ " + b.ljust(w - 4) + " │" for b in body]
        lines.append("╰" + "─" * (w - 2) + "╯")
    else:
        lines += [" " + title, "", " " + prompt, ""]
        lines += [(" ❯ " if i == sel else "   ") + o for i, o in enumerate(options)]
        lines += ["", " Enter to select · ↑/↓ to navigate · Esc to cancel"]
    out.write("\x1b[2J\x1b[H" + "\r\n".join(lines))
    out.flush()


fd = sys.stdin.fileno()
tty.setcbreak(fd)
out.write("\x1b[?25l")
while not os.path.exists(trigger):
    time.sleep(0.02)
glyphs = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"
end = time.monotonic() + 1.0
i = 0
while time.monotonic() < end:
    out.write(f"\r{glyphs[i % len(glyphs)]} Working… {i * 3}% (esc to interrupt)")
    out.flush()
    i += 1
    time.sleep(1 / 12)
sel = 0
draw(sel)
with open(os.path.join(drawn_dir, mode), "w") as f:
    f.write(str(time.monotonic_ns()))
buf = b""
while True:
    buf += os.read(fd, 16)
    while buf:
        if buf[:3] in (b"\x1b[A", b"\x1bOA"):
            sel, buf = max(0, sel - 1), buf[3:]
        elif buf[:3] in (b"\x1b[B", b"\x1bOB"):
            sel, buf = min(len(options) - 1, sel + 1), buf[3:]
        elif buf[:1] in (b"\r", b"\n"):
            out.write("\x1b[2J\x1b[H" + f"chose: {options[sel]}\r\n")
            out.flush()
            time.sleep(600)
        elif buf.startswith(b"\x1b") and len(buf) < 3:
            break
        else:
            buf = buf[1:]
            continue
        draw(sel)
