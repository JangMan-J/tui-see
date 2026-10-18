# Test screens

`fixture-100x30.ansi` and `nano-100x30.ansi` are viewport rows in the format of `zellij action dump-screen --ansi`:
one line per row, SGR styling only. They were converted from cell grids captured on 2026-10-10 through the
project's PTY + `@xterm/headless` path (`.scratch/overlay/capture.ts`):

- `fixture`: `.scratch/overlay/fixture.py`, a curses screen with two panels, a nested double-line modal, a
  highlighted row, four coloured buttons, a braille spinner, a title bar and a status bar.
- `nano`: `nano --ignorercfiles .scratch/overlay/fixture.py`, GNU nano 9.2.

Each cell became `ESC[0;<attrs>m` plus its character, emitted only when the style changed.

`tui-test-fixture-100x30.png` and `tui-test-fixture-100x30-zoom1.5.png` are screenshots of the same fixture
taken with tui-test 0.1.0 (`tui-test screenshot -o <file> [--zoom 1.5]`) on 2026-10-12: a third-party renderer
with its own font and line drawing, framed in a window with a title bar and padding. Hand-measured viewports:
x39 y62, cells 10x21 px at zoom 1; x58.5 y93, cells 15x31.5 px at zoom 1.5.
