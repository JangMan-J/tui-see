<div align="center">

<img src=".github/assets/tui-see-banner.svg" width="100%" alt="tui-see — terminal screen inspector">

# tui-see

**A CLI and MCP server for inspecting terminal screens and driving interactive programs.**

**English** · [简体中文](README.zh-CN.md)

[What it does](#what-it-does) · [Get started](#get-started) · [MCP tools](#mcp-tools) · [How it works](#how-it-works) · [Build from source](#build-from-source)

</div>

`tui-see` turns a terminal screen into numbered objects with row and column bounds. Start a program in a private terminal, attach to a running session or inspect a single viewport. An agent can find a menu entry, send a key and read just the cells that changed.

Live cells and ANSI input preserve text and styles. Screenshots give geometry only: there’s no OCR, and a box doesn’t imply a clickable control. Inspection runs locally. The optional `decide` tool sends the full screen and selected crops to a model endpoint, even when you specify a region. It defaults to OpenRouter.

## What it does

- **Locate text and borders.** `tui-see look` reports numbered objects and their cell bounds. Add `--json` for scripts or `--overlay` for a PNG with matching numbers.
- **Watch a program redraw.** `tui-see stream -- <program>` writes newline-delimited JSON, starting with a full screen and then reporting changes in position, style and motion.
- **Use a running terminal.** `stream_list` finds external `tui-test` sessions and Zellij panes. `stream_attach` connects to one without taking over its lifetime.
- **Check the effect of input.** Send a key, text or a click with `stream_input`. Start `wait` before a short-lived message appears to catch it between updates.

## Get started

The installer supports Linux, WSL2 and macOS on x86-64 and Arm64. On Windows, run it inside WSL2.

```sh
curl -fsSL https://raw.githubusercontent.com/JangMan-J/tui-see/main/install.sh | sh
```

It checks the release archive against `SHA256SUMS` and installs `tui-see`, `tui-test` and `tui-trial` in `~/.local/bin`. Put that directory on `PATH`, or set `TUI_SEE_INSTALL_DIR` before installing.

<details>
<summary>Install just <code>tui-see</code> with Cargo</summary>

Use the prebuilt binary with cargo-binstall:

```sh
cargo binstall tui-see
```

Or compile the crate:

```sh
cargo install tui-see
```

The built-in terminal can run programs on its own. To attach to an external `tui-test` session, install the companion binary as well. Set `TUI_TEST_BIN` if `tui-test` isn’t in the same directory as `tui-see` or on `PATH`.

</details>

Use `printf` to put two labels on a single line and see where they land. No desktop window is needed. Put `--capture-command` after the other options, followed by the command and its arguments.

```sh
tui-see look --cols 24 --rows 3 --capture-command printf 'Open   Save\n'
```

```text
live terminal capture
24x3 cells · cursor hidden or unknown · snapshot 235e658c · zones A-L (3x4, row-major) · 2 objects
#1   text  A  r0       c0-3  "Open"
#2   text  B  r0       c7-10  "Save"
```

`Save` occupies columns 7 through 10 of row 0. The letter `B` identifies its zone in the default 3×4 grid. Object numbers apply to this snapshot only.

To connect an MCP client, print the configuration for the installed executable:

```sh
tui-see --mcp
```

Merge the printed `mcpServers` entry into the client’s configuration. The client runs `tui-see mcp` over stdio. Only give trusted clients access: the server can execute local commands and send input to attached programs.

## MCP tools

| Tool | What to pass or expect |
| --- | --- |
| `stream_start` | Pass `argv`, for example `["top"]`. Save the returned `session_id` and `seq` with the initial screen. |
| `stream_list`, `stream_attach` | Reuse a handle in `sessions` or pass a name from `external_sessions`, including `zellij:<session>:<pane>`. |
| `stream_read` | Pass the last `seq` as `after_seq` to wait for changes. Omit it to request the current screen. |
| `stream_input` | Supply one of `key`, `text` or `click`. Include `after_seq` to observe the screen in the same call. |
| `stream_stop` | Terminate a program started here, or detach and leave an external program running. |
| `inspect_screen` | Locate objects in a session, a command’s output, a file or the focused window. Set `image: true` for a numbered overlay. |
| `inspect_ansi` | Read styled rows from a live session, preserving spacing, colors and emphasis. |
| `grid`, `wait` | Read box interiors and marker positions, or wait for literal text with `contains`. |
| `delta` | Get an initial image, then cropped changes. Readers of one session share its image baseline. |
| `act_at` | Move a selection with arrow keys. Verify each step before sending an optional final key. |
| `steer`, `guard` | Guide a moving marker. Use `safe_hold` to start a bounded guard on arrival, or `stop: true` to stop the guard. |
| `decide` | Check a visual claim against screen images and save the evidence. Set `endpoint: "local"` for a compatible local model server. |

To inspect just the second label, call `inspect_screen` with the same viewport and select zone B:

```json
{"capture_argv":["printf","Open   Save\n"],"cols":24,"rows":3,"region":"B","image":true}
```

For live input, coordinates refer to the whole terminal, even inside a crop. A `region` rectangle is inclusive: `[top, left, bottom, right]`, counting from 0. In a mouse-aware app with the same layout, `"click":{"row":0,"col":8}` targets the middle of `Save`. If `dispatched` is true but the screen hasn’t changed, call `stream_read` before sending another click.

## How it works

**Terminal updates.** `src/tui_test.rs` starts a pseudoterminal with the vendored `tui-see-pty` engine and reads its cells in memory. `src/vision_stream.rs` groups redraws into updates normally spaced at least 200 ms apart. A quiet screen produces no periodic output. Motion lists retain up to 64 entries each.

`wait` checks the current screen and each frame captured while it waits. If `wait` sees the text in a captured frame, it remembers the match even if the message disappears before the next update goes out. It can’t look back at text that was already gone when the wait began. In an external session, a message that appears and disappears between samples can go undetected.

A keyframe initializes the grid from `fill`, then applies `runs` using that message’s `styles`. A delta applies its `runs` to the screen identified by `base_seq`. Pass the latest `seq` as `after_seq` while the region and zone grid stay the same. Omit `after_seq` on the first read after changing either. If a reader falls behind, `resync: true` supplies a fresh screen without the missed motion history.

**Screenshots.** For a PNG or JPEG, pass `--image`, `--cols` and `--rows` to `tui-see look`. The grid detector in `src/grid.rs` looks for cell boundaries that follow long edges and avoid cutting through glyphs. Automatic detection expects the terminal to span at least 55% of each image dimension. If padding or window chrome shifts the grid, give the exact pixel rectangle with `--viewport x,y,width,height`. Prefer PNG: JPEG artifacts can produce extra objects.

On Linux, `--active-window` uses Spectacle on KDE Wayland or `xprop` and ImageMagick’s `import` on X11. A focused window defaults to its client area. To read the actual characters instead, use a live session or a viewport export command. Overlays use bundled JetBrains Mono by default (`TUISEE_FONT` overrides it). `look` keeps the latest 32 overlays in its runtime directory, normally `$XDG_RUNTIME_DIR/tui-see`; set `TUISEE_DIR` to change it.

**Recording and replay.** `tui-trial frames --record --out frames.ndjson -- <program>` saves a run. Use `tui-trial run` to replay it or `tui-trial gauntlet` to compare analysis methods on the same recordings. The [entrant guide](entrants/README.md) covers optional external implementations.

## Build from source

Use stable Rust (the PTY crates require Rust 1.90 or newer) and Python 3 on Linux or macOS. From the repository root, run the CI checks and build all three binaries:

```sh
sh -n install.sh
cargo test --locked -p tui-see -p tui-trial
cargo build --release --locked --bin tui-see --bin tui-trial --bin tui-test
python3 scripts/check-mcp.py target/release/tui-see
```

The MCP check starts a private terminal, exercises input and screen updates, and checks that detaching leaves an external session running.

---

<div align="center">

[Entrant specification](docs/entrant-spec.md) · [MIT License](LICENSE) · [tui-test license](vendor/tui-test/LICENSE) · [Font license](assets/fonts/OFL.txt)

</div>
