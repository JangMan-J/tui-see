#!/usr/bin/env python3
"""Check --mcp, the stdio protocol, and vision against a Microsoft tui-test capture."""

import argparse
import base64
import json
import os
from pathlib import Path
import queue
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time


TOOLS = {"inspect_screen", "stream_start", "stream_read", "stream_input", "stream_stop"}
ROOT = Path(__file__).resolve().parent.parent


class Client:
    def __init__(self, process, timeout):
        self.process = process
        self.timeout = timeout
        self.next_id = 0
        self.messages = queue.Queue()
        self.reader = threading.Thread(target=self.read_messages, daemon=True)
        self.reader.start()

    def read_messages(self):
        try:
            for line in self.process.stdout:
                self.messages.put(json.loads(line))
        except Exception as error:
            self.messages.put(error)
        finally:
            self.messages.put(EOFError("MCP server closed stdout"))

    def send(self, message):
        self.process.stdin.write(json.dumps(message).encode() + b"\n")
        self.process.stdin.flush()

    def notify(self, method):
        self.send({"jsonrpc": "2.0", "method": method})

    def request(self, method, params):
        self.next_id += 1
        request_id = self.next_id
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        deadline = time.monotonic() + self.timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"MCP {method} exceeded {self.timeout}s")
            try:
                message = self.messages.get(timeout=remaining)
            except queue.Empty:
                raise TimeoutError(f"MCP {method} exceeded {self.timeout}s") from None
            if isinstance(message, Exception):
                raise message
            if message.get("id") != request_id:
                # Notifications may arrive between a request and its response.
                if "id" in message:
                    raise AssertionError(f"unexpected MCP response: {message}")
                continue
            if "error" in message:
                raise AssertionError(f"MCP {method} failed: {message['error']}")
            return message["result"]


def call_tool(client, name, **arguments):
    response = client.request("tools/call", {"name": name, "arguments": arguments})
    assert not response.get("isError", False), response
    return response


def apply_update(update, previous=None):
    """Decode the public reversible wire format, including cell widths and styles."""
    cols, rows = update["cols"], update["rows"]
    if update["type"] == "keyframe":
        glyph, width, style = update["fill"]
        cells = [(glyph, width, update["styles"][style])] * (cols * rows)
    else:
        assert previous and update["base_seq"] == previous["seq"], update
        assert (cols, rows) == (previous["cols"], previous["rows"]), update
        cells = previous["cells"].copy()
    for run in update["runs"]:
        if "text" in run:
            glyphs = list(run["text"])
        elif "glyphs" in run:
            glyphs = run["glyphs"]
        else:
            glyphs = [run["repeat"]] * run["len"]
        start = run["row"] * cols + run["col"]
        for offset, glyph in enumerate(glyphs):
            cells[start + offset] = (glyph, run.get("width", 1), update["styles"][run["style"]])
    return {"cols": cols, "rows": rows, "cells": cells,
            "cursor": update["cursor"], "seq": update["seq"]}


def screen_text(screen):
    return "\n".join("".join(glyph or " " for glyph, width, _ in
                              screen["cells"][row * screen["cols"]:(row + 1) * screen["cols"]]
                              if width != 0) for row in range(screen["rows"]))


def png_size(result):
    images = [item for item in result["content"] if item["type"] == "image"]
    assert len(images) == 1 and images[0]["mimeType"] == "image/png", "missing PNG overlay"
    png = base64.b64decode(images[0]["data"], validate=True)
    assert png.startswith(b"\x89PNG\r\n\x1a\n") and png[12:16] == b"IHDR", "invalid PNG"
    width, height = struct.unpack(">II", png[16:24])
    assert width > 0 and height > 0, "empty PNG"
    return width, height


def check_stream(client):
    def call(name, **arguments):
        return call_tool(client, name, **arguments)["structuredContent"]

    # The raw target exposes exactly which bytes reached its own PTY. Mouse
    # reporting lets the same check verify zero-based click conversion.
    target = r"""
import os, tty

tty.setraw(0)
os.write(1, ("\x1b[?1000h\x1b[?1006h\x1b[2J\x1b[H"
             "┌──────┐\r\n│READY │\r\n└──────┘"
             "\x1b[5;1HRECEIVED 0 ").encode())
received = b""
while True:
    chunk = os.read(0, 4096)
    if not chunk:
        break
    received += chunk
    if chunk == b"~":
        continue
    os.write(1, ("\x1b[5;1H\x1b[2KRECEIVED " + str(len(received)) + " " + received.hex()).encode())
"""
    first = call("stream_start", argv=[sys.executable, "-c", target], cols=120, rows=8)
    session_id = first["session_id"]
    screen = apply_update(first["update"])
    try:
        assert first["update"]["type"] == "keyframe", first
        for _ in range(6):
            if "READY" in screen_text(screen):
                break
            result = call("stream_read", session_id=session_id, after_seq=screen["seq"], timeout_ms=2000)
            assert result["update"], result
            screen = apply_update(result["update"], screen)
        else:
            raise AssertionError("raw input fixture never became ready")

        inspected = call_tool(client, "inspect_screen", session_id=session_id)
        data = inspected["structuredContent"]
        assert data["session_id"] == session_id and data["seq"] == screen["seq"], data
        assert not any(item["type"] == "image" for item in inspected["content"]), "overlay must be opt-in"
        assert data["objects"] and all("id" in obj and "cells" in obj for obj in data["objects"]), data
        assert any(obj["kind"] == "box" and obj["cells"] == [0, 0, 2, 7] for obj in data["objects"]), data
        overlaid = call_tool(client, "inspect_screen", session_id=session_id, image=True)
        assert overlaid["structuredContent"]["seq"] == screen["seq"], overlaid
        png_size(overlaid)

        def received_bytes():
            match = re.search(r"RECEIVED (\d+) ([0-9a-f]*)", screen_text(screen))
            assert match, screen_text(screen)
            payload = bytes.fromhex(match.group(2))
            assert len(payload) == int(match.group(1)), (match.groups(), payload)
            return payload

        def send_input(**arguments):
            nonlocal screen
            result = call("stream_input", session_id=session_id, after_seq=screen["seq"], timeout_ms=2000, **arguments)
            assert result["dispatched"] and result["effect"] == "unverified", result
            assert result["update"] and not result["timed_out"], result
            screen = apply_update(result["update"], screen)
            return result

        first_input = send_input(key="Right")
        assert first_input["update"]["type"] == "delta", first_input
        arrow = received_bytes()
        assert arrow in (b"\x1b[C", b"\x1bOC"), arrow
        send_input(key="Right")  # Intentional second dispatch must not be deduplicated.
        assert received_bytes() == arrow * 2
        send_input(text="hi")
        assert received_bytes() == arrow * 2 + b"hi"
        prior = received_bytes()
        send_input(click={"row": 2, "col": 3})
        clicked = received_bytes()[len(prior):]
        assert b"\x1b[<0;4;3M" in clicked, clicked
        assert received_bytes().startswith(prior)

        # Late readers recover a numbered baseline; duplicate reads do not replay
        # visual updates or repeat any of the input actions.
        resync = call("stream_read", session_id=session_id, after_seq=0, timeout_ms=0)
        assert resync["resync"] and resync["update"]["type"] == "keyframe", resync
        assert apply_update(resync["update"])["cells"] == screen["cells"]
        duplicate = call("stream_read", session_id=session_id, after_seq=screen["seq"], timeout_ms=0)
        assert duplicate["update"] is None and duplicate["timed_out"], duplicate

        invalid = [
            {}, {"key": "Right", "text": "bad"}, {"key": ""}, {"text": ""},
            {"text": "\n"}, {"key": "DefinitelyNotAKey"},
            {"click": {"row": 8, "col": 0}}, {"key": "Right", "after_seq": screen["seq"] + 100},
        ]
        for arguments in invalid:
            result = client.request("tools/call", {"name": "stream_input", "arguments": {"session_id": session_id, **arguments}})
            assert result.get("isError"), (arguments, result)
        result = client.request("tools/call", {"name": "stream_input", "arguments": {"session_id": "missing-stream", "text": "bad"}})
        assert result.get("isError"), result
        unchanged = call("stream_read", session_id=session_id, after_seq=screen["seq"], timeout_ms=250)
        assert unchanged["update"] is None, unchanged

        # A dispatched input can have no visible effect. Its timeout must not
        # cause an automatic retry; the next visible report proves one '~'.
        prior = received_bytes()
        quiet = call("stream_input", session_id=session_id, after_seq=screen["seq"], text="~", timeout_ms=250)
        assert quiet["dispatched"] and quiet["timed_out"] and quiet["update"] is None, quiet
        send_input(text="z")
        assert received_bytes() == prior + b"~z", received_bytes()
    finally:
        assert call("stream_stop", session_id=session_id)["stopped"]
    result = client.request("tools/call", {"name": "stream_input", "arguments": {"session_id": session_id, "key": "Right"}})
    assert result.get("isError"), result


def check_vision(result):
    assert not result.get("isError", False), result
    data = result["structuredContent"]
    assert (data["cols"], data["rows"]) == (100, 30), data
    assert isinstance(data["objects"], list) and data["objects"], "no geometric objects"
    width, height = png_size(result)
    assert any(item["type"] == "text" and item.get("text") for item in result["content"])
    return len(data["objects"]), (width, height)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", default=str(ROOT / "target/release/tuisee"))
    parser.add_argument("--timeout", type=float, default=15, help="seconds per request (default: 15)")
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    found = shutil.which(args.binary)
    binary = Path(found or args.binary).resolve(strict=True)
    config_output = subprocess.run([str(binary), "--mcp"], capture_output=True, check=True, timeout=args.timeout)
    assert not config_output.stderr, config_output.stderr.decode(errors="replace")
    config = json.loads(config_output.stdout)
    assert set(config["mcpServers"]) == {"tuisee"}, config
    server = config["mcpServers"]["tuisee"]
    advertised = Path(server["command"])
    assert advertised.is_absolute() and advertised.resolve(strict=True) == binary, server
    assert server["args"] == ["mcp"], server
    fixture = ROOT / "tests/data/tui-test-fixture-100x30.png"
    assert fixture.is_file(), fixture

    with tempfile.TemporaryDirectory(prefix="tuisee-mcp-check-") as runtime, tempfile.TemporaryFile() as stderr:
        environment = os.environ.copy()
        environment["TUISEE_DIR"] = runtime
        process = subprocess.Popen(
            [server["command"], *server["args"]],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr, env=environment,
        )
        client = Client(process, args.timeout)
        try:
            initialized = client.request("initialize", {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "tuisee-mcp-check", "version": "1.0"},
            })
            assert initialized["serverInfo"]["name"] == "tuisee", initialized
            client.notify("notifications/initialized")
            listing = client.request("tools/list", {})
            names = {tool["name"] for tool in listing["tools"]}
            assert names == TOOLS and len(listing["tools"]) == len(TOOLS), sorted(names)
            assert not listing.get("nextCursor"), "unexpected tools pagination"
            look_schema = next(tool["inputSchema"] for tool in listing["tools"] if tool["name"] == "inspect_screen")
            assert {"session_id", "image_path", "cols", "rows"} <= set(look_schema["properties"]), look_schema
            assert not {"pane", "session"} & set(look_schema["properties"]), look_schema
            check_stream(client)
            arguments = {"image_path": str(fixture), "cols": 100, "rows": 30, "image": True}
            looked = client.request("tools/call", {"name": "inspect_screen", "arguments": arguments})
            objects, size = check_vision(looked)
            assert objects == 45, f"fixture geometry changed: expected 45 objects, got {objects}"
            screenshot_alias = client.request("tools/call", {"name": "inspect_screenshot", "arguments": arguments})
            assert check_vision(screenshot_alias) == (objects, size)
            alias = client.request("tools/call", {"name": "look", "arguments": arguments})
            assert check_vision(alias) == (objects, size)
            legacy = client.request("tools/call", {"name": "tui_look", "arguments": arguments})
            assert check_vision(legacy) == (objects, size), "legacy alias changed vision output"
            assert legacy["structuredContent"]["objects"] == looked["structuredContent"]["objects"]
        except Exception:
            stderr.seek(0)
            details = stderr.read().decode(errors="replace")
            if details:
                print(details, file=sys.stderr)
            raise
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.terminate()
                try:
                    process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            client.reader.join(timeout=2)
            process.stdout.close()
    print(f"PASS {binary}: --mcp, initialize, {len(TOOLS)} tools, owned tui-test stream/input/click/resync, live numbered shapes, inspect_screen + compatibility aliases; "
          f"Microsoft tui-test screenshot -> {objects} objects and {size[0]}x{size[1]} PNG")


if __name__ == "__main__":
    main()
