# `tui-see` (with `tui-trial`)

`tui-see` lets an agent drive a terminal program with keys, text, and mouse clicks, and see the resulting changes as positioned text, styles, and motion. Vendored Microsoft `tui-test` runs owned terminals in-process via `tui-test-rs` (pure-Rust `alacritty_terminal` backend) and also provides the `tui-test` binary for external attachable sessions. `tui-see` interprets that output in Rust and sends a baseline followed by compact updates. For an already-running terminal, `tui-see` can capture the viewport itself and return numbered objects with cell coordinates.

## Install

### Prebuilt binaries (Linux, WSL2, and macOS)

Downloads the matching GitHub Release tarball (`tui-see`, `tui-trial`, and sibling `tui-test`), verifies its SHA-256 against `SHA256SUMS`, and installs to `~/.local/bin` (override with `TUI_SEE_INSTALL_DIR`):

```sh
curl -fsSL https://raw.githubusercontent.com/JangMan-J/tui-see/main/install.sh | sh
tui-see --mcp
```

Or via [`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall) (configured via `[package.metadata.binstall]` in `Cargo.toml`):

```sh
cargo binstall --git https://github.com/JangMan-J/tui-see tui-see
```

**Platform support:**
- **Linux (`x86_64`, `aarch64`)**: Full support — PTY streaming, MCP, ANSI capture, Zellij panes, and active-window desktop capture (KDE Wayland via Spectacle; X11 via `xprop` + ImageMagick `import`).
- **Windows (WSL2)**: Run the Linux build inside WSL2. Native Windows is not supported (the runtime uses Unix process groups and non-blocking `poll`/`fcntl`).
- **macOS (`aarch64`, `x86_64`)**: Full PTY streaming, MCP, ANSI capture, Zellij panes, and overlay rendering (bundled JetBrains Mono, no fontconfig required). Active-window desktop capture (`active_window: true`) is Linux-only; use `stream_attach`, `stream_start`, or `capture_argv` on macOS.

### Build from source

Building requires Rust (edition 2024, ≥ 1.90) on Linux or macOS. Overlay rendering uses the bundled JetBrains Mono font by default (override with `TUISEE_FONT`).

```sh
cargo build --release --locked --bin tui-see --bin tui-trial --bin tui-test
install -Dm755 target/release/tui-see target/release/tui-trial target/release/tui-test "$HOME/.local/bin/"
```

The optional [external entrants](entrants/README.md) have their own build script, `./scripts/build-entrants.sh`. Native presets are built into `tui-trial`.

## MCP

Print a client configuration block with the absolute path of the executable being invoked:

```sh
tui-see --mcp
```

It emits JSON with this shape (the command path comes from your installation):

```json
{
  "mcpServers": {
    "tui-see": {
      "command": "/absolute/path/to/tui-see",
      "args": ["mcp"]
    }
  }
}
```

Add the entry to the MCP client configuration. `tui-see mcp` starts the stdio server.

| Tool | When to use it |
|---|---|
| `stream_list` | Find live handles in `sessions` and available native tui-test session names in `external_sessions`. |
| `stream_attach` | Connect by `name` to an already-running tui-test session. Returns its handle and initial visual keyframe. |
| `stream_start` | Launch a program by passing its executable and arguments as `argv`. Returns a session ID, sequence number, and initial screen. |
| `stream_read` | Pass the session ID and the last `seq` as `after_seq` to get a change. Omit `after_seq` for the complete current screen. |
| `stream_input` | Send one named key, literal text, or a cell click to the session. Pass your last `seq` as `after_seq` to receive a compact observation in the same call. |
| `stream_stop` | Release the handle. An owned program terminates. An attached external program keeps running. |
| `grid` | Read the latest source grid with exact box interiors, active chips, marker IDs, heading, and wall distances. |
| `wait` | Wait for literal visible text. Checks each incoming terminal frame, including changes between stream deliveries. |
| `act_at` | Move a visible cursor chip toward a row and column, verifying each arrow step. Optionally send a final key at verified arrival. |
| `steer` | Guide a moving chip toward a target along unblocked axes. Use `safe_hold` to arm the guard when it arrives. |
| `guard` | Arm, inspect, or stop a bounded background reflex that turns away from walls and specified glyphs. |
| `delta` | Request a cropped visual change with numbered shapes, cell coordinates, and motion since the previous image observation. |
| `inspect_screen` | Locate objects using a live `session_id`, a terminal viewport command (`capture_argv`), or the focused desktop window (`active_window: true`). The last two require `cols` and `rows`. Request `image: true` for the optional overlay. |
| `inspect_ansi` | Read styled text rows from a live session. Supply the same `session_id` and optional `region` as for live `inspect_screen`. |

The ANSI snapshot appears once in `content[0].text`, with CRLF between rows. It preserves cell spacing, effective colors, bold, dim and underline. A wide glyph cut by a region boundary appears as a space. The metadata carries the screen dimensions, absolute region, visible cursor within the region and observation `seq`. Only an explicit `inspect_ansi` call returns this dump.

For example, use `inspect_screen` with the session ID to locate a highlighted row. Save the returned `seq`, then call `stream_input` with that ID, `after_seq`, and `"key": "Down"`. Compare the returned update with the previous screen. Object numbers refer to a single inspection. For a mouse-aware program, use a shape’s center as `"click": {"row": 3, "col": 12}`. Cell coordinates start at zero.

A successful input receipt means Tuisee dispatched the action once. The next visual change may also include animation or other background activity. If the input call times out waiting for a visible change, continue with `stream_read` to observe later output.

### Inspect or drive an already-running app

Call `stream_list`. If the app is already in `sessions`, use its `session_id`. Otherwise pass its name from `external_sessions` to `stream_attach`, for example `{"name":"demo"}`. Use the returned handle for numbered overlays, ANSI snapshots, cell diffs, keyboard or mouse input, and movement controls. Repeated attachments from the same server reuse the handle. Stopping an attached handle or disconnecting this MCP server leaves the external program running.

When a recording is available, Tuisee can follow its timestamped ANSI events. Otherwise it samples the current styled cells. Changes that occur entirely between samples can be missed.

For a terminal managed elsewhere, use its interactive attach client as the `argv` of `stream_start` when available. This starts a client connected to the original app. The host terminal determines what happens when its client disconnects.

For a single observation, `inspect_screen` can acquire the screen itself. Pass the terminal's viewport export command in `capture_argv` to keep acquisition text-based. Tuisee runs the executable and literal arguments on the server, reads its UTF-8 rows (including ANSI styles), and returns recognized objects with text and coordinates. For example, a 100×30 named tui-test terminal can be inspected with `{"capture_argv":["tui-test","--session","demo","text"],"cols":100,"rows":30}`.

On a graphical desktop, `{"active_window":true,"cols":100,"rows":30}` captures the focused window inside Tuisee and returns numbered shapes and cell bounds. Keep the target terminal focused for this call. The default grid covers the window client area. If the terminal adds tabs, menus or padding, use `viewport` to specify the terminal area as `x,y,width,height` in pixels. This pixel source supplies geometry. Use a cell or ANSI source when the agent needs the actual text. Both live sources accept `region`; the overlay is opt-in. Existing PNG, JPEG and ANSI files remain supported for offline inspection.

### Inspect or follow a region

Pass `region` to `inspect_screen`, `inspect_ansi`, `stream_start`, `stream_attach`, `stream_read`, or `stream_input`. A zone letter such as `"A"` uses the default 3×4 grid. Supply `"zones": "4x6"` to use a different grid. A rectangle such as `[3, 0, 12, 16]` selects inclusive, zero-based **top, left, bottom, right** cell coordinates. Inputs and results use absolute screen coordinates.

For example, after finding a board with `inspect_screen`, use its `cells` rectangle for subsequent observations:

```json
{"session_id":"<id>","region":[3,0,12,16]}
```

With `inspect_screen`, this returns intersecting numbered objects and clips their bounds and text to the selection. `"image": true` adds a cropped overlay with matching IDs and absolute rulers. With `stream_read`, the same request establishes a regional keyframe. On subsequent calls repeat the region and pass its last `seq` as `after_seq`. The reader skips changes it can place outside the selection. If a busy frame exceeds the motion detail limit, the update reports `"details_complete": false`. When switching regions or zone grids, omit `after_seq` to establish a fresh baseline.

On `stream_input`, `region` selects what to observe after dispatch. A click still uses absolute coordinates. In a regional keyframe, initialize only the cells inside the returned `region` from `fill`; `rows` and `cols` describe the entire terminal.

### Mechanical movement

Use the `session_id` returned by `stream_start` or `stream_attach` for each operation. Choose `act_at` for a cursor that moves one step per key. For example, an agent can request arrival at row 4, column 8, with an optional Enter at the destination. The control loop checks intermediate cells and reports the reason if movement stalls, diverges, or becomes ambiguous.

Use `steer` for a marker that continues moving after a keypress. The optional guard uses the marker’s observed or retained heading to check the next cell and nearby wall. It tries an unobstructed perpendicular turn and logs actions. The surrounding detected box supplies the default boundary. Optional inclusive `bounds` in the order top, left, bottom, right can narrow the permitted area. Pass the same rectangle as `hold_bounds` to `steer` with `safe_hold: true` to arm it at arrival in the same call. TTL, action limits and explicit stop bound the worker’s lifetime.

## Inspect a terminal from the CLI

```sh
tui-see look --active-window --cols 100 --rows 30
tui-see look --cols 100 --rows 30 --capture-command tui-test --session demo text
tui-see look --image shot.png --cols 120 --rows 40
tui-see look --image shot.png --cols 120 --rows 40 --viewport 39,62,1200,840
```

Each object has a zone letter, inclusive zero-based row and column bounds, and a containing object where applicable. The optional overlay uses the same numbers as the object list. Desktop captures and saved images report geometry. A live session or viewport-export command also supplies terminal text.

## Evaluation (`tui-trial`)

Use `tui-trial frames --record --out frames.ndjson -- ./my-tui` to record a program, `tui-trial watch -- ./my-tui` to run the live entrant engine, `tui-trial frames --from-jsonl` to convert saved viewport rows, `tui-trial run` to replay a recording, and `tui-trial gauntlet` to compare combinations of analysis stages. See `tui-trial <command> --help` for input and output options.

## Stream a terminal

```sh
tui-see stream --cols 82 --rows 30 -- ./my-tui
```

`tui-see` launches the command in-process via `tui-test-rs` and reads live terminal cells directly from its Rust terminal emulator without writing intermediate recordings to disk. Output changes are the units `tui-see` observes. An application can combine several drawing operations in one write.

The CLI writes one JSON update per line. The first update establishes the viewport. Later updates describe changed cells by position and style, with motion observed between deliveries. Each update reports up to 64 entries per motion list and counts any omitted details. The ordinary delivery interval is at least 200 ms. A quiet screen produces no periodic keyframe. `tui-see` sends a fresh baseline when the dimensions change or when encoding the whole screen costs less than describing the changes. An MCP reader can also request a fresh baseline by omitting its sequence number. A reader that falls behind receives the current screen with `resync: true`. Motion history from missed deliveries is unavailable.

Coordinates are zero-based. A keyframe fills the grid from `fill`, then applies the positioned `runs`. A delta applies runs to `base_seq`. Each run uses a local style index and carries text, individual graphemes, or a repeated glyph and count. `cursor` gives the current position or null for hidden. `observed_at_ms` timestamps the source, while `t_ms` timestamps delivery.

For programs paced by a clock supported by libfaketime, you can slow the program itself. For example, `tui-see stream -- faketime -m -f "+0 x0.25" ./my-tui` runs its clock at quarter speed. The capture and delivery clocks continue at normal speed.

## How it works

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
- **Rendering:** box-drawing and block characters are drawn as shapes, the way terminals draw them. Other glyphs use the bundled JetBrains Mono font (override with `TUISEE_FONT`) with system symbol/CJK fallbacks.
- **Overlay files:** written to `$XDG_RUNTIME_DIR/tui-see` (falling back to `/run/user/$UID/tui-see`, override with `TUISEE_DIR`); the newest 32 are kept.

## Tests

```sh
cargo test --workspace
python3 scripts/check-mcp.py target/release/tui-see
```

The MCP check launches a private terminal to verify stream updates and cleanup. The screenshot regression tests use saved images in `tests/data/`.

- **Box-character table:** checked against Unicode character names.
- **Synthetic screen:** the full object list is written by hand from the screen's design.
- **Fixture screen:** a curses app with panels, a modal, buttons and bands; its known shapes are checked.
- **Agreement:** rendering a screen and reading it back through the pixel path gives exactly the cell path's objects. This is checked for the synthetic screen, the fixture, and nano.
- **Framed screens:** the synthetic and fixture renders inside a window with a title bar and uneven padding give the same objects, at the right viewport.
- **Third-party renderer:** two tui-test screenshots of the fixture (zoom 1, and zoom 1.5 with 31.5 px rows) give the same objects as the cells, with the viewport detected or given.

Each grid-finding step was removed once to confirm a test fails without it: the long-edge term, centring on the body, and the 1 px ink margin.

The fixture and nano rows are in `tests/data/`.


Measured on 2026-10-12 with tui-test 0.1.0 screenshots (framed, padded): the fixture gave all 45 objects at zoom 1, 1.5 and 2, and on a light canvas. nano gave 63 of 64 objects; the other difference is nano's block cursor, which tui-test draws and the earlier capture did not. A screenshot look takes 140–380 ms.

## Limits

- **Screenshot geometry:** cols × rows must be known, and the terminal must cover at least 55 % of the image width and height. Whole-cell placement is centred on the terminal body, so a terminal far off-centre in a much larger uniform area can land a whole cell off. Check the reported viewport, or pass `viewport`.
- **No OCR:** a screenshot gives shapes only, with no text.
- **Compression:** JPEG artifacts add false objects. A quality-60 copy of the fixture gave 54 objects instead of 45.
- **Missing glyphs:** emoji and other glyphs missing from the installed fonts render as hollow boxes in the overlay. The text list keeps the real characters.
- **Kinds are geometric:** focus, selection, checkboxes, and clickability are not recognized.
