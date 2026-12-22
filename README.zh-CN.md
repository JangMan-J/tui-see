<div align="center">

<img src=".github/assets/tui-see-banner.svg" width="100%" alt="tui-see — 终端画面检查工具">

# tui-see

**通过命令行或 MCP 服务器查看终端画面，操作交互式程序。**

[English](README.md) · **简体中文**

[主要功能](#主要功能) · [快速上手](#快速上手) · [MCP 工具](#mcp-工具) · [工作原理](#工作原理) · [从源码构建](#从源码构建)

</div>

`tui-see` 为终端画面中的对象编号，标出它们占据的行和列。你可以在独立终端中启动程序，连接已有会话，或只查看当前画面。智能体可以按位置找到菜单项，发送按键，然后只读取有变化的单元格。

从终端单元格或 ANSI 输入中可以直接读出文字和样式。对于截图，工具只能分析形状和位置，不做文字识别，也不会把方框当作可点击的控件。画面分析在本地完成。若调用可选的 `decide` 工具，即使只选了一个区域，工具也会把完整画面和局部截图一起发给模型服务（默认为 OpenRouter）。

## 主要功能

- **定位文字和边框。** `tui-see look` 列出对象编号和单元格范围。加上 `--json` 便于脚本处理，或用 `--overlay` 生成带对应编号的 PNG 图片。
- **观察程序重绘。** `tui-see stream -- <program>` 逐行输出 JSON，先给出完整画面，再报告位置、样式和运动变化。
- **连接已有终端。** `stream_list` 列出外部 `tui-test` 会话和 Zellij 窗格。用 `stream_attach` 连接后，断开时不会关闭原程序。
- **核对输入效果。** 用 `stream_input` 发送按键、文字或鼠标点击。要捕捉一闪而过的提示，先用 `wait` 等待指定文字。

## 快速上手

安装脚本支持 x86-64 和 Arm64 架构的 Linux、WSL2 和 macOS。在 Windows 上，请在 WSL2 内运行。

```sh
curl -fsSL https://raw.githubusercontent.com/JangMan-J/tui-see/main/install.sh | sh
```

脚本根据 `SHA256SUMS` 校验压缩包，将 `tui-see`、`tui-test` 和 `tui-trial` 安装到 `~/.local/bin`。将此目录加入 `PATH`，或在安装前用 `TUI_SEE_INSTALL_DIR` 指定其他目录。

<details>
<summary>用 Cargo 单独安装 <code>tui-see</code></summary>

用 cargo-binstall 安装预编译程序：

```sh
cargo binstall tui-see
```

也可以自行编译：

```sh
cargo install tui-see
```

内置终端可以独立运行程序。若要连接外部 `tui-test` 会话，还需安装配套的 `tui-test`。如果它既不在 `tui-see` 所在的目录中，也不在 `PATH` 中，请用 `TUI_TEST_BIN` 指定路径。

</details>

用 `printf` 模拟一行终端输出，看看工具如何定位两个标签。这个例子不需要图形界面。把 `--capture-command` 放在其他选项之后，紧接着写要执行的命令及其参数。

```sh
tui-see look --cols 24 --rows 3 --capture-command printf 'Open   Save\n'
```

```text
live terminal capture
24x3 cells · cursor hidden or unknown · snapshot 235e658c · zones A-L (3x4, row-major) · 2 objects
#1   text  A  r0       c0-3  "Open"
#2   text  B  r0       c7-10  "Save"
```

`Save` 位于第 0 行的第 7 至 10 列。字母 `B` 表示它在默认 3×4 网格中的分区。对象编号只在本次快照中有效。

要接入 MCP 客户端，先输出当前可执行文件对应的配置：

```sh
tui-see --mcp
```

将输出中的 `mcpServers` 条目合并到客户端配置中。客户端通过标准输入输出运行 `tui-see mcp`。服务器可以执行本地命令，也可以向已连接的程序发送输入，因此请只向可信客户端开放权限。

## MCP 工具

| 工具 | 参数和用途 |
| --- | --- |
| `stream_start` | 传入 `argv`，例如 `["top"]`。将返回的 `session_id` 和 `seq` 与初始画面一起保存。 |
| `stream_list`、`stream_attach` | 复用 `sessions` 中的句柄，或传入 `external_sessions` 中的名称，如 `zellij:<session>:<pane>`。 |
| `stream_read` | 将上次的 `seq` 作为 `after_seq` 传入以等待更新。省略它则读取当前完整画面。 |
| `stream_input` | 在 `key`、`text` 和 `click` 中选一项。传入 `after_seq` 可在同一次调用中查看输入后的画面。 |
| `stream_stop` | 终止由本服务器启动的程序；对于外部程序，只断开连接。 |
| `inspect_screen` | 从会话、命令输出、文件或当前焦点窗口中定位对象。设为 `image: true` 可获取带编号的标注图。 |
| `inspect_ansi` | 读取会话中带样式的文本行，保留间距、颜色和强调样式。 |
| `grid`、`wait` | 查看边框内部范围和标记位置，或用 `contains` 等待指定的字面文本。 |
| `delta` | 先获取基准图，之后只获取发生变化的局部图像。同一会话中的读取方共享基准图。 |
| `act_at` | 用方向键移动选中项，逐步确认位置，到达后可再发送一个按键。 |
| `steer`、`guard` | 引导移动中的标记。用 `safe_hold` 在到达后启动有时限的自动避障，用 `stop: true` 停止避障。 |
| `decide` | 根据画面判断指定的显示问题是否存在，并保存判断依据。设为 `endpoint: "local"` 可使用兼容的本地模型服务。 |

只查看第二个标签时，用相同的视口调用 `inspect_screen`，并选择 B 区：

```json
{"capture_argv":["printf","Open   Save\n"],"cols":24,"rows":3,"region":"B","image":true}
```

即使只查看局部，输入坐标仍相对于整个终端。用 `region` 指定矩形时，按上、左、下、右的顺序填写边界坐标（`[top, left, bottom, right]`）。行列从 0 开始编号，边界也在选区内。在布局相同且支持鼠标的应用中，`"click":{"row":0,"col":8}` 会点击 `Save` 中部。若 `dispatched` 为真但画面尚未变化，先调用 `stream_read` 查看后续更新，再决定是否重试。

## 工作原理

**终端更新。** `src/tui_test.rs` 使用仓库内的 `tui-see-pty` 引擎启动伪终端，直接从内存读取单元格。`src/vision_stream.rs` 将多次重绘合并成一次更新，通常两次更新至少间隔 200 毫秒。画面不变时不会定期输出。每个运动列表最多保留 64 条记录。

`wait` 会检查当前画面和等待期间采集到的每一帧。即使提示在下一次画面更新发出前就消失了，只要采集到了这一帧，就能匹配到提示。调用 `wait` 前已经消失的文字无法回查。外部会话采用定时采样时，两次采样之间出现又消失的提示也可能漏掉。

关键帧先用 `fill` 初始化网格，再按当前消息中的 `styles` 应用 `runs`。增量帧则把 `runs` 应用到 `base_seq` 指定的画面上。区域和分区网格不变时，下次读取就把最新的 `seq` 作为 `after_seq` 传入。更换区域或网格后，首次读取时省略 `after_seq`。如果读取进度落后，`resync: true` 表示本次返回了新的完整画面，不包含错过的运动历史。

**截图。** 读取 PNG 或 JPEG 时，向 `tui-see look` 传入 `--image`、`--cols` 和 `--rows`。`src/grid.rs` 优先选择与长边重合、又不切穿字形的单元格边界。自动检测要求终端宽高分别至少占图片宽高的 55%。若留白或窗口装饰导致网格错位，可用 `--viewport x,y,width,height` 指定精确的像素范围。建议使用 PNG，JPEG 压缩伪影可能被误判为额外的对象。

在 Linux 上，`--active-window` 在 KDE Wayland 下使用 Spectacle，在 X11 下使用 `xprop` 和 ImageMagick 的 `import`。默认捕获焦点窗口的客户区。若需要实际字符，请改用实时会话或导出视口内容的命令。标注图默认使用内置的 JetBrains Mono 字体，可用 `TUISEE_FONT` 替换。`look` 在运行时目录中保留最近 32 张标注图，通常位于 `$XDG_RUNTIME_DIR/tui-see`，可用 `TUISEE_DIR` 更改。

**录制与回放。** `tui-trial frames --record --out frames.ndjson -- <program>` 可以录制一次运行过程。用 `tui-trial run` 回放，或用 `tui-trial gauntlet` 在同一批录制数据上比较不同分析方法。[外部实现指南](entrants/README.md)介绍了如何接入其他实现。

## 从源码构建

在 Linux 或 macOS 上使用稳定版 Rust（伪终端相关的 crate 要求 Rust 1.90 或更高版本）和 Python 3。在仓库根目录执行 CI 检查并构建三个程序：

```sh
sh -n install.sh
cargo test --locked -p tui-see -p tui-trial
cargo build --release --locked --bin tui-see --bin tui-trial --bin tui-test
python3 scripts/check-mcp.py target/release/tui-see
```

MCP 检查会启动独立终端，验证输入和画面更新，并确认断开外部会话后原程序仍在运行。

---

<div align="center">

[分析接口规范](docs/entrant-spec.md) · [MIT 许可证](LICENSE) · [tui-test 许可证](vendor/tui-test/LICENSE) · [字体许可证](assets/fonts/OFL.txt)

</div>
