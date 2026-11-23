# Tuisee (`tuisee`)

Tuisee streams a program’s terminal changes through Microsoft `tui-test`. It also reads a Zellij pane or a terminal screenshot and returns numbered objects: boxes, colour bands, buttons, rules, and text. Each object has a zone letter and cell coordinates. An optional overlay image carries the same numbers. Detection uses terminal cells, colours, geometry, and changes over time, without rules for particular applications or prompts.

The live harness also sends explicit input and waits for visible text.
See [LIVE-HARNESS.md](LIVE-HARNESS.md) for the agent loop, build steps, and owned fzf demonstration.
The input receipt confirms dispatch only, never the intended effect.

## Build and install

Requires Rust, Linux, fontconfig and a monospace font. The stream command requires Microsoft `tui-test`. Capturing existing Zellij panes requires Zellij with `list-panes --json`, targeted `dump-screen`, and `subscribe` support, plus Coreutils `timeout`. Screenshot input works without a running Zellij session.

```sh
cargo build --release --locked
install -Dm755 target/release/tuisee "$HOME/.local/bin/tuisee"
```

The optional [external entrants](entrants/README.md) have their own build script, `./scripts/build-entrants.sh`. Native presets are built into Tuisee.

## MCP

Print a client configuration block with the absolute path of the executable being invoked:

```sh
tuisee --mcp
```

It emits JSON with this shape (the command path comes from your installation):

```json
{
  "mcpServers": {
    "tuisee": {
      "command": "/absolute/path/to/tuisee",
      "args": ["mcp"]
    }
  }
}
```

Add the entry to your MCP client's configuration. `tuisee mcp` starts the stdio server; `--mcp` only prints configuration. Restart an existing server process after updating the binary. Tool names are listed below; the older `tui_`-prefixed names also remain callable.

| Tool | What it does |
|---|---|
| `stream_start` | Starts a program in a private tui-test terminal and returns its first keyframe and session ID |
| `stream_read` | Reads the next update after a sequence number, or a fresh keyframe when the reader needs to catch up |
| `stream_stop` | Stops the owned program and closes its capture session |
| `panes` | Lists visible Zellij terminal and plugin panes, dimensions, title, tab, focus, and the calling pane |
| `look` | Returns numbered objects and JSON in `structuredContent`, with an optional overlay image |
| `delta` | Returns cropped image changes, keyframes, and motion between observations |
| `grid` | Reads exact box interiors, cursor, chips, and persistent per-pane markers |
| `input` | Sends one key or literal text to an explicit pane and reports dispatch |
| `wait` | Waits for literal visible text within a bounded deadline |
| `act_at` | Moves a live cursor chip to absolute row/col using one arrow per verified step |
| `steer` | Opt-in bounded axis steering toward explicit row/col with logged wall/avoid guards |
| `guard` | Arms, inspects, or stops a persistent opt-in wall/avoid reflex |

`look` arguments:
- `pane`: a pane id, for example `terminal_3` or `3`.
- Instead of `pane`: `image_path` (PNG or JPEG terminal screenshot) with `cols` and `rows`. Window chrome and padding around the terminal are found automatically.
- `viewport`: screenshots only. The terminal area inside the image as `x,y,w,h` pixels, when detection gets it wrong.
- `session`: the Zellij session. Default: the current one.
- `image`: whether to return the overlay. Default `false`; use `true` for an image.
- `zones`: the zone grid as rows × cols. Default `3x4`, letters A–L.
- `max_objects`: the most objects to list. Default 150.

The observation and wait tools are read-only. The input tool can change the target app.

## Output

```text
pane terminal_1 · session work · "lazygit"
100x30 cells · cursor r12 c4 · snapshot 3f9a1c2e · zones A-L (3x4, row-major) · 45 objects
overlay /run/user/1000/tuisee/3f9a1c2e.png
#23  box   G  r9-15    c52-85  "Confirm"  in #8
#31  chip  G  r13      c60-64  "Yes"  in #23
#32  chip  G  r13      c72-75  "No"  in #23
```

For a screenshot, the first line also reports the grid it used, for example `viewport x39 y62 1000x630 px, cell 10x21 px (detected)`.

Rows `r` and columns `c` are 0-based and inclusive. `in #23` names the smallest box or band that contains the object. JSON adds each object's centre cell, its position inside the container (0.0–1.0), its colour, and the cells of a label folded into a button.

Kinds describe shape, not purpose:

| Kind | Shape |
|---|---|
| `box` | Closed frame of box-drawing characters; its text is the title in the top border |
| `bar` | Colour band spanning at least 90 % of the width |
| `row` | One-row colour band wider than 12 cells, such as a highlighted list item |
| `chip` | One-row colour band of at most 12 cells, such as a coloured button |
| `block` | Multi-row colour area |
| `rule` | Line characters outside every box |
| `text` | Characters joined across single blank cells, split where the background colour changes |
| `glyph` | One character |

A band that holds exactly one text run absorbs it, so `chip "Yes"` is one object.

## Command line

```sh
tuisee panes
tuisee look --pane terminal_3
tuisee look --pane 3 --json --out /tmp/screen.png
tuisee look --image shot.png --cols 120 --rows 40
tuisee look --image shot.png --cols 120 --rows 40 --viewport 39,62,1200,840
tuisee delta --pane terminal_3 --overlay --json
tuisee frames --from-zellij-jsonl capture.jsonl --cols 100 --dt-ms 200 --out frames.ndjson
```

`frames --record` records a fixture in an isolated Zellij session. `watch`, `run`, and `gauntlet` provide live observation, saved-frame replay, and comparisons of entrant combinations. Use each command's `--help` for its options.

## Stream a terminal through tui-test

```sh
tuisee stream --cols 82 --rows 30 -- ./my-tui
```

Tuisee launches the command in a private [Microsoft tui-test](https://github.com/microsoft/tui-test) terminal. Its timestamped ANSI output feeds a persistent Rust terminal emulator. A program can split an escape sequence across writes, overwrite a previous cell, or switch screen buffers. The private recording grows for the lifetime of the session and is removed when it closes. Output events are the units Tuisee observes. An application can combine several drawing operations in one event.

The CLI writes one JSON update per line. The first update establishes the viewport. Later updates describe changed cells by position and style, with motion observed between deliveries. Each update reports up to 64 entries per motion list and counts any omitted details. The ordinary delivery interval is at least 200 ms. A quiet screen produces no periodic keyframe. Tuisee sends a fresh baseline when the dimensions change or when encoding the whole screen costs less than describing the changes. An MCP reader can also request a fresh baseline by omitting its sequence number. A reader that falls behind receives the current screen with `resync: true`. Motion history from missed deliveries is unavailable.

Coordinates are zero-based. A keyframe fills the grid from `fill`, then applies the positioned `runs`. A delta applies runs to `base_seq`. Each run uses a local style index and carries text, individual graphemes, or a repeated glyph and count. `cursor` gives the current position or null for hidden. `observed_at_ms` timestamps the source, while `t_ms` timestamps delivery.

For programs paced by a clock supported by libfaketime, you can slow the program itself. For example, `tuisee stream -- faketime -m -f "+0 x0.25" ./my-tui` runs its clock at quarter speed. The capture and delivery clocks continue at normal speed.

## How it works

- **Pane input:** `zellij action dump-screen --ansi` gives styled rows, and `vt100` turns them into cells. Each cell's features come straight from its character and colours. A box-drawing character has arms toward the cell edges. A changed background is a fill. Any visible character is ink.
- **Finding the grid in a screenshot:** the cell size and position come from the pixels.
  - Edges are split by run length. Short runs are glyph edges; long runs are fill sides, band edges, box lines, and window chrome.
  - Cell boundaries are the comb `phase + k * pitch` that crosses the fewest glyph edges and the most long edges. Glyphs rarely touch a cell boundary; fills and bands end exactly on one. Pitch ranges over 55–100 % of the image size divided by cols or rows, so fractional cell sizes work.
  - Whole-cell placement centres the grid on the largest region of the most common colour, which is the terminal body inside a window.
- **Screenshot input:** the viewport is cut into the cell grid and each cell is measured:
  - Its background is the median of a ring just inside the cell border.
  - Ink is any pixel far from that background, at least 1 px inside the cell. Renderers let a line overhang into the next cell by a pixel.
  - An arm is a stroke from the centre that reaches the cell edge.
  - The screen background is the large colour farthest in brightness from the text.
- **Shapes:** both inputs produce the same per-cell features, and one assembler builds shapes from them:
  - Fills are row runs of one colour that stack when their spans match.
  - Boxes are rectangular holes in a 3-pixel-per-cell frame of line arms, with title gaps bridged.
  - Rules are leftover line cells.
  - Text is runs of ink.
- **Rendering:** box-drawing and block characters are drawn as shapes, the way terminals draw them. Other glyphs come from fontconfig's `monospace` font (override with `TUISEE_FONT`).
- **Overlay files:** written to `$XDG_RUNTIME_DIR/tuisee` (falling back to `/run/user/$UID/tuisee`, override with `TUISEE_DIR`); the newest 32 are kept.

## Tests

```sh
cargo test
python3 scripts/check-mcp.py target/release/tuisee
```

Live tests create and clean up private Zellij sessions. Plugin capture uses Zellij's bundled About plugin. The two Microsoft `tui-test` screenshot fixtures and the tests that read them are included in `tests/data/`; running those regression tests does not require installing `tui-test`.

- **Box-character table:** checked against Unicode character names.
- **Synthetic screen:** the full object list is written by hand from the screen's design.
- **Fixture screen:** a curses app with panels, a modal, buttons and bands; its known shapes are checked.
- **Agreement:** rendering a screen and reading it back through the pixel path gives exactly the cell path's objects. This is checked for the synthetic screen, the fixture, and nano.
- **Framed screens:** the synthetic and fixture renders inside a window with a title bar and uneven padding give the same objects, at the right viewport.
- **Third-party renderer:** two tui-test screenshots of the fixture (zoom 1, and zoom 1.5 with 31.5 px rows) give the same objects as the cells, with the viewport detected or given.

Each grid-finding step was removed once to confirm a test fails without it: the long-edge term, centring on the body, and the 1 px ink margin.

The fixture and nano rows are in `tests/data/`.

Measured on 2026-10-10 against the Python prototype in `.scratch/overlay/`: the pixel path reproduced its 45 objects on the fixture screenshot exactly. A look at a 212×55 pane takes about 100 ms after the first call.

Measured on 2026-10-12 with tui-test 0.1.0 screenshots (framed, padded): the fixture gave all 45 objects at zoom 1, 1.5 and 2, and on a light canvas. nano gave 63 of 64 objects; the other difference is nano's block cursor, which tui-test draws and the earlier capture did not. A screenshot look takes 140–380 ms.

## Limits

- **Screenshot geometry:** cols × rows must be known, and the terminal must cover at least 55 % of the image width and height. Whole-cell placement is centred on the terminal body, so a terminal far off-centre in a much larger uniform area can land a whole cell off. Check the reported viewport, or pass `viewport`.
- **No OCR:** a screenshot gives shapes only, with no text.
- **Compression:** JPEG artifacts add false objects. A quality-60 copy of the fixture gave 54 objects instead of 45.
- **Lossy dump:** Zellij's dump drops styled blank cells without an explicit background, such as an inverse-only empty highlight, and zero-width characters.
- **Missing glyphs:** emoji and other glyphs missing from the installed fonts render as hollow boxes in the overlay. The text list keeps the real characters.
- **Kinds are geometric:** focus, selection, checkboxes, and clickability are not recognized.
- **Input targeting:** input uses an explicit pane and one key or literal text. Object numbers are not input targets.
