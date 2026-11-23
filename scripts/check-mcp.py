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


TOOLS = {"inspect_screen", "stream_start", "stream_read", "stream_input", "stream_stop",
         "stream_list", "grid", "delta", "wait", "act_at", "steer", "guard"}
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
        listed = call("stream_list")["sessions"]
        owned = next(item for item in listed if item["session_id"] == session_id)
        assert owned["argv"] == [sys.executable, "-c", target], owned
        assert (owned["cols"], owned["rows"]) == (120, 8) and not owned["ended"], owned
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
        for _ in range(3):
            if b"\x1b[<0;4;3m" in received_bytes()[len(prior):]:
                break
            # Press and release may be observed in separate frames; read the
            # pending release without dispatching the click a second time.
            result = call("stream_read", session_id=session_id, after_seq=screen["seq"], timeout_ms=2000)
            assert result["update"], result
            screen = apply_update(result["update"], screen)
        clicked = received_bytes()[len(prior):]
        assert clicked == b"\x1b[<0;4;3M\x1b[<0;4;3m", clicked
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
    assert all(item["session_id"] != session_id for item in call("stream_list")["sessions"])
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


def check_game(client, executable):
    """Exercise the actual TuiGames Mines selection through the owned MCP session."""
    def call(name, **arguments):
        return call_tool(client, name, **arguments)["structuredContent"]

    first = call("stream_start", argv=[executable], cols=100, rows=30)
    session_id = first["session_id"]
    before = apply_update(first["update"])
    try:
        for _ in range(5):
            read = call("stream_read", session_id=session_id, after_seq=before["seq"], timeout_ms=400)
            if read["update"]:
                before = apply_update(read["update"], before)
            elif "Mines" in screen_text(before) or "MINES" in screen_text(before):
                break
        inspected = call_tool(client, "inspect_screen", session_id=session_id, image=True)
        assert inspected["structuredContent"]["objects"], inspected
        assert inspected["structuredContent"]["seq"] == before["seq"], inspected
        png_size(inspected)
        right = call("stream_input", session_id=session_id, after_seq=before["seq"], key="Right", timeout_ms=2000)
        assert right["update"], right
        moved = apply_update(right["update"], before)
        changed = [i for i, (old, new) in enumerate(zip(before["cells"], moved["cells"])) if old != new]
        assert changed, "Mines Right had no visible effect"
        left = call("stream_input", session_id=session_id, after_seq=moved["seq"], key="Left", timeout_ms=2000)
        assert left["update"], left
        restored = apply_update(left["update"], moved)
        assert all(restored["cells"][i] == before["cells"][i] for i in changed), changed
        # Mines spaces its cells two terminal columns apart. Navigation must
        # follow observed positions instead of assuming one arrow == one cell.
        arrival = call("act_at", session_id=session_id, row=4, col=3,
                       from_row=4, from_col=1, step_col=2, timeout_ms=3000)
        assert arrival["stage"] == "arrived" and arrival["verified_arrival"] == [4, 3], arrival
        assert arrival["steps"] == [{"key": "Right", "from": [4, 1], "at": [4, 3]}], arrival
        returned = call("act_at", session_id=session_id, row=4, col=1,
                        from_row=4, from_col=3, step_col=2, timeout_ms=3000)
        assert returned["stage"] == "arrived" and returned["verified_arrival"] == [4, 1], returned
    finally:
        assert call("stream_stop", session_id=session_id)["stopped"]


def check_controls(client):
    def call(name, **arguments):
        return call_tool(client, name, **arguments)["structuredContent"]

    def start(*arguments):
        first = call("stream_start", argv=[sys.executable, str(ROOT / "tests/fixtures/owned_session.py"), *arguments], cols=40, rows=12)
        session = first["session_id"]
        ready = call("wait", session_id=session, contains="READY commits:0", timeout_ms=2000)
        assert ready["matched"] and not ready["timed_out"], ready
        return session

    session = start()
    try:
        exact = call("grid", session_id=session)
        assert (exact["rows"], exact["cols"]) == (12, 40), exact
        assert any(box["rect"] == [0, 0, 6, 14] for box in exact["boxes"]), exact
        assert len(exact["chips"]) == 1 and exact["chips"][0]["rect"] == [3, 3, 3, 3], exact
        assert exact["chips"][0]["glyph"] == "X" and exact["chips"][0]["bg"] != [0, 0, 0], exact
        assert exact["source_revision"] > 0 and exact["source_age_ms"] >= 0, exact
        literal = call("wait", session_id=session, contains="commits:[0-9]", timeout_ms=60)
        assert not literal["matched"] and literal["timed_out"], literal
        arrived = call("act_at", session_id=session, row=3, col=5, key="Enter", timeout_ms=3000)
        assert arrived["stage"] == "backend-dispatched" and arrived["verified_arrival"] == [3, 5], arrived
        assert [step["key"] for step in arrived["steps"]] == ["Right", "Right"], arrived
        assert call("wait", session_id=session, contains="commits:1", timeout_ms=2000)["matched"]
        refusal = client.request("tools/call", {"name": "act_at", "arguments": {
            "session_id": session, "row": 0, "col": 5, "key": "Enter", "timeout_ms": 3000}})
        assert refusal.get("isError"), refusal
        refused = refusal["structuredContent"]
        assert refused["stage"] == "refused" and refused["reason"] == "clamped", refused
        assert refused["key_fired"] is False, refused
        moved = call("steer", session_id=session, row=3, col=3, timeout_ms=3000)
        assert moved["stage"] == "arrived" and moved["at"] == [3, 3], moved
        # The failed navigation must not have fired its optional commit key.
        assert call("wait", session_id=session, contains="commits:1", timeout_ms=2000)["matched"]
        assert not call("wait", session_id=session, contains="commits:2", timeout_ms=60)["matched"]

        full = call_tool(client, "delta", session_id=session, keyframe=True, image=True)
        full_data = full["structuredContent"]
        assert full_data["keyframe"] and full_data["crop_rect"] == [0, 0, 11, 39], full_data
        full_size = png_size(full)
        call("stream_input", session_id=session, key="Right", timeout_ms=2000)
        crop = call_tool(client, "delta", session_id=session, min_delivery_ms=0, image=True)
        data = crop["structuredContent"]
        assert data["kind"] == "delta" and data["delivered"] and not data["keyframe"], data
        top, left, bottom, right = data["crop_rect"]
        assert top <= 3 <= bottom and left <= 3 < 4 <= right, data
        size = png_size(crop)
        assert size[0] < full_size[0] and size[1] < full_size[1], (size, full_size, data)
        quiet = call_tool(client, "delta", session_id=session, min_delivery_ms=0)
        assert quiet["structuredContent"]["kind"] == "no_change", quiet
        assert not any(item["type"] == "image" for item in quiet["content"]), quiet
        text_keyframe = call_tool(client, "delta", session_id=session, keyframe=True, image=False)
        assert text_keyframe["structuredContent"]["keyframe"], text_keyframe
        assert not any(item["type"] == "image" for item in text_keyframe["content"]), text_keyframe

        held = call("steer", session_id=session, row=3, col=4, safe_hold=True, hold_bounds=[1, 1, 5, 7], timeout_ms=2000)
        assert held["stage"] == "arrived" and held["guard_armed"], held
        status = call("guard", session_id=session, status=True)
        assert status["status"] == "armed" and status["bounds"] == [1, 1, 5, 7], status
        stopped = call("guard", session_id=session, stop=True)
        assert stopped["status"] == "stopped" and stopped["stop_reason"] == "disarmed", stopped

        armed = call("guard", session_id=session, ttl_ms=150, max_actions=4)
        assert armed["stage"] == "armed", armed
        time.sleep(0.3)
        expired = call("guard", session_id=session, status=True)
        assert expired["status"] == "stopped" and expired["stop_reason"] == "ttl_expired", expired
        call("guard", session_id=session, ttl_ms=30000, max_actions=4)
    finally:
        assert call("stream_stop", session_id=session)["stopped"]
    missing = client.request("tools/call", {"name": "guard", "arguments": {"session_id": session, "status": True}})
    assert missing.get("isError"), missing

    # A guard must keep observing and turning after its arming call returned.
    automatic = start("--automatic")
    try:
        armed = call("guard", session_id=automatic, ttl_ms=4000, max_actions=1)
        assert armed["stage"] == "armed", armed
        time.sleep(2.7)
        status = call("guard", session_id=automatic, status=True)
        assert status["status"] == "stopped" and status["stop_reason"] == "max_actions", status
        assert status["actions_taken"] == 1 and status["steps"][0]["key"] == "Up", status
        assert call("wait", session_id=automatic, contains="turns:1", timeout_ms=2000)["matched"]
    finally:
        assert call("stream_stop", session_id=automatic)["stopped"]

    bounded = start("--automatic")
    try:
        armed = call("guard", session_id=bounded, ttl_ms=4000, max_actions=1, bounds=[1, 1, 5, 7])
        assert armed["stage"] == "armed" and armed["bounds"] == [1, 1, 5, 7], armed
        time.sleep(1.5)
        status = call("guard", session_id=bounded, status=True)
        assert status["status"] == "stopped" and status["stop_reason"] == "max_actions", status
        assert status["actions_taken"] == 1, status
        step = status["steps"][0]
        assert step["key"] == "Up" and step["reason"] == "region_guard" and step["from"] == [3, 7], status
        assert call("wait", session_id=bounded, contains="turns:1", timeout_ms=2000)["matched"]
    finally:
        assert call("stream_stop", session_id=bounded)["stopped"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", default=str(ROOT / "target/release/tuisee"))
    parser.add_argument("--timeout", type=float, default=15, help="seconds per request (default: 15)")
    parser.add_argument("--mines", default=shutil.which("mines"), help="TuiGames Mines executable (detected on PATH by default)")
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
            check_controls(client)
            if args.mines:
                check_game(client, args.mines)
            assert call_tool(client, "stream_list")["structuredContent"]["sessions"] == []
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
    print(f"PASS {binary}: --mcp, initialize, {len(TOOLS)} tools, owned tui-test stream/input/click/resync, act_at/steer/guard, cropped delta, live numbered shapes, inspect_screen + compatibility aliases; "
          f"Microsoft tui-test screenshot -> {objects} objects and {size[0]}x{size[1]} PNG")
    print(f"PASS real TuiGames Mines: {args.mines}" if args.mines else "SKIP real TuiGames Mines: executable absent (supply --mines)")


if __name__ == "__main__":
    main()
