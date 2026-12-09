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


TOOLS = {"inspect_ansi", "inspect_screen", "stream_start", "stream_attach", "stream_read", "stream_input", "stream_stop",
         "stream_list", "grid", "delta", "wait", "act_at", "steer", "guard", "decide"}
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


def call_tool(client, tool_name, **arguments):
    response = client.request("tools/call", {"name": tool_name, "arguments": arguments})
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


def apply_region(update, previous=None):
    """Decode only the advertised inclusive region; reject outside cell data."""
    top, left, bottom, right = update["region"]
    if update["type"] == "keyframe":
        glyph, width, style = update["fill"]
        cells = {(row, col): (glyph, width, update["styles"][style])
                 for row in range(top, bottom + 1) for col in range(left, right + 1)}
    else:
        assert previous and update["base_seq"] == previous["seq"], update
        assert update["region"] == previous["region"], update
        cells = previous["cells"].copy()
    for run in update["runs"]:
        glyphs = list(run["text"]) if "text" in run else run.get("glyphs")
        if glyphs is None:
            glyphs = [run["repeat"]] * run["len"]
        for offset, glyph in enumerate(glyphs):
            coordinate = (run["row"], run["col"] + offset)
            assert coordinate in cells, ("cell outside requested region", coordinate, update)
            cells[coordinate] = (glyph, run.get("width", 1), update["styles"][run["style"]])
    if update["cursor"] is not None:
        assert tuple(update["cursor"]) in cells, update
    return {"seq": update["seq"], "region": update["region"], "cells": cells}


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
        board_slice = [4, 1, 4, 3]
        regional = call("stream_read", session_id=session_id, region=board_slice, timeout_ms=0)
        exact = apply_region(regional["update"])
        assert exact["cells"] == {(4, col): before["cells"][4 * 100 + col] for col in range(1, 4)}, exact
        board_ansi = call_tool(client, "inspect_ansi", session_id=session_id, region=board_slice)
        assert board_ansi["structuredContent"]["seq"] == regional["seq"]
        board_text = re.sub(r"\x1b\[[0-9;]*m", "", board_ansi["content"][0]["text"])
        assert board_text == "".join(exact["cells"][(4, col)][0] or " " for col in range(1, 4))
        board_image = call_tool(client, "inspect_screen", session_id=session_id, region=board_slice, image=True)
        assert board_image["structuredContent"]["region"] == board_slice, board_image["structuredContent"]
        assert all(obj["cells"][0] == obj["cells"][2] == 4 for obj in board_image["structuredContent"]["objects"]), board_image["structuredContent"]
        crop_size, full_size = png_size(board_image), png_size(inspected)
        assert crop_size[0] < full_size[0] and crop_size[1] < full_size[1], (crop_size, full_size)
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


def check_regions(client):
    def call(name, **arguments):
        return call_tool(client, name, **arguments)["structuredContent"]

    rectangle = [1, 1, 5, 13]
    first = call("stream_start", argv=[sys.executable, str(ROOT / "tests/fixtures/owned_session.py"), "--regional"],
                 cols=40, rows=12, region=rectangle)
    session = first["session_id"]
    try:
        assert first["update"]["region"] == rectangle, first
        apply_region(first["update"])
        assert call("wait", session_id=session, contains="READY", timeout_ms=2000)["matched"]
        # Wait for the delivered frame too: wait observes source frames, which
        # can precede the stream's coalesced delivery.
        state = apply_region(first["update"])
        for _ in range(5):
            if state["cells"][(3, 3)][0] == "X":
                break
            read = call("stream_read", session_id=session, region=rectangle,
                        after_seq=state["seq"], timeout_ms=2000)
            assert read["update"], read
            state = apply_region(read["update"], state)
        assert state["cells"][(3, 3)][0] == "X", state
        assert len(state["cells"]) == 65, state

        full = call_tool(client, "inspect_screen", session_id=session, image=True)
        selected = call_tool(client, "inspect_screen", session_id=session, region=rectangle)
        data = selected["structuredContent"]
        assert data["region"] == rectangle and data["seq"] == state["seq"], data
        assert not any(item["type"] == "image" for item in selected["content"]), "region PNG must be optional"
        for args, expected in [({}, [0, 0, 11, 39]), ({"region": rectangle}, rectangle),
                               ({"region": "A", "zones": "2x2"}, [0, 0, 5, 19])]:
            dump = call_tool(client, "inspect_ansi", session_id=session, **args)
            meta = dump["structuredContent"]
            assert meta["region"] == expected and meta["seq"] == data["seq"], meta
            assert len(dump["content"]) == 1 and dump["content"][0]["type"] == "text"
            ansi = dump["content"][0]["text"]
            lines = re.sub(r"\x1b\[[0-9;]*m", "", ansi).split("\r\n")
            top, left, bottom, right = expected
            assert len(lines) == bottom - top + 1
            assert all(len(line) == right - left + 1 for line in lines)
            assert lines[3-top][3-left] == "X" and ";48;2;" in ansi
            assert ("READY" in ansi) == (top <= 7 <= bottom)
        original = {obj["id"]: obj for obj in full["structuredContent"]["objects"]}
        assert data["objects"], data
        for obj in data["objects"]:
            before = original[obj["id"]]
            r0, c0, r1, c1 = before["cells"]
            clipped = [max(1, r0), max(1, c0), min(5, r1), min(13, c1)]
            assert obj["cells"] == clipped, (before, obj)
            if clipped != before["cells"]:
                assert obj["clipped"] is True, obj
        marker = next(obj for obj in data["objects"] if obj["kind"] == "chip")
        assert marker["cells"] == [3, 3, 3, 3] and marker["text"] == "X", marker
        assert "READY" not in json.dumps(data), data
        cropped = call_tool(client, "inspect_screen", session_id=session, region=rectangle, image=True)
        full_size, crop_size = png_size(full), png_size(cropped)
        assert crop_size[0] < full_size[0] and crop_size[1] < full_size[1], (crop_size, full_size)
        zone = call("inspect_screen", session_id=session, region="A", zones="3x4")
        assert zone["region"] == [0, 0, 3, 9], zone
        assert any(obj["id"] == marker["id"] and obj["cells"] == [3, 3, 3, 3] for obj in zone["objects"]), zone
        single = call("stream_read", session_id=session, region=[3, 3, 3, 3], timeout_ms=0)
        assert apply_region(single["update"])["cells"][(3, 3)][0] == "X", single
        zoned = call("stream_read", session_id=session, region="B", zones="2x2", timeout_ms=0)
        assert zoned["update"]["region"] == [0, 20, 5, 39], zoned
        assert all(cell[0] in ("", " ") for cell in apply_region(zoned["update"])["cells"].values()), zoned

        moved = call("stream_input", session_id=session, key="Right", region=rectangle,
                     after_seq=state["seq"], timeout_ms=2000)
        assert moved["dispatched"] and moved["update"]["region"] == rectangle, moved
        assert moved["update"]["type"] == "delta", moved
        state = apply_region(moved["update"], state)
        assert state["cells"][(3, 3)][0] == " " and state["cells"][(3, 4)][0] == "X", state
        # Enter changes commits on row 7 only. A region consumer receives no
        # outside cells and does not wake for that unrelated visual update.
        quiet = call("stream_input", session_id=session, key="Enter", region=rectangle,
                     after_seq=state["seq"], timeout_ms=300)
        assert quiet["dispatched"] and quiet["timed_out"] and quiet["update"] is None, quiet
        assert call("wait", session_id=session, contains="commits:1", timeout_ms=2000)["matched"]
        unchanged = call("stream_read", session_id=session, region=rectangle,
                         after_seq=state["seq"], timeout_ms=60)
        assert unchanged["timed_out"] and unchanged["update"] is None, unchanged
        # The receipt may advance the global cursor after proving that none of
        # this region's cells changed. The next regional delta uses that cursor.
        state["seq"] = unchanged["seq"]
        call("stream_input", session_id=session, key="Right", timeout_ms=2000)
        next_read = call("stream_read", session_id=session, region=rectangle,
                         after_seq=state["seq"], timeout_ms=2000)
        assert next_read["update"]["type"] == "delta", next_read
        state = apply_region(next_read["update"], state)
        assert state["cells"][(3, 4)][0] == " " and state["cells"][(3, 5)][0] == "X", state

        # Stale consumers get a clipped standalone keyframe, including when an
        # input produced no in-region visual change.
        stale = call("stream_read", session_id=session, region=rectangle, after_seq=0, timeout_ms=0)
        assert stale["resync"] and stale["update"]["type"] == "keyframe", stale
        assert apply_region(stale["update"])["cells"] == state["cells"], stale
        stale_input = call("stream_input", session_id=session, text="~", region=rectangle,
                           after_seq=0, timeout_ms=60)
        assert stale_input["dispatched"] and stale_input["resync"] and stale_input["timed_out"], stale_input
        assert apply_region(stale_input["update"])["cells"] == state["cells"], stale_input
        for name in ("inspect_screen", "inspect_ansi", "stream_read", "stream_input"):
            for invalid in ([5, 1, 1, 13], [0, 0, 12, 1], "Z"):
                args = {"session_id": session, "region": invalid}
                if name == "stream_input":
                    args["key"] = "Enter"
                rejected = client.request("tools/call", {"name": name, "arguments": args})
                assert rejected.get("isError"), (args, rejected)
        future = client.request("tools/call", {"name": "stream_input", "arguments": {
            "session_id": session, "region": rectangle, "after_seq": stale["seq"] + 100,
            "key": "Enter"}})
        assert future.get("isError"), future
        assert not call("wait", session_id=session, contains="commits:2", timeout_ms=60)["matched"]
    finally:
        assert call("stream_stop", session_id=session)["stopped"]


def check_ansi_file(client):
    before = call_tool(client, "stream_list")["structuredContent"]["sessions"]
    with tempfile.TemporaryDirectory(prefix="tuisee-ansi-check-") as directory:
        path = Path(directory) / "screen.ansi"
        path.write_text("┌─────┐\r\n│  \x1b[43mX\x1b[0m  │\r\n└─────┘")
        result = call_tool(client, "inspect_screen", ansi_path=str(path), cols=20, rows=5)
        data = result["structuredContent"]
        assert (data["cols"], data["rows"]) == (20, 5), data
        assert any(obj["kind"] == "box" and obj["cells"] == [0, 0, 2, 6] for obj in data["objects"]), data
        assert any(obj["kind"] == "chip" and obj["cells"] == [1, 3, 1, 3] and obj["text"] == "X"
                   for obj in data["objects"]), data
        assert not any(item["type"] == "image" for item in result["content"]), result
        cropped = call_tool(client, "inspect_screen", ansi_path=str(path), cols=20, rows=5,
                            region=[1, 2, 1, 4], image=True)
        assert cropped["structuredContent"]["region"] == [1, 2, 1, 4], cropped["structuredContent"]
        png_size(cropped)
    assert call_tool(client, "stream_list")["structuredContent"]["sessions"] == before


def check_attach(client, server, environment, timeout):
    """Attach to a real native session without taking ownership of its lifetime."""
    sibling = Path(server["command"]).resolve().parent / "tui-test"
    native = os.environ.get("TUI_TEST_BIN") or (str(sibling) if sibling.is_file() else None) or shutil.which("tui-test")
    assert native, "tui-test executable is required for external attach verification"
    name = f"tuisee-attach-check-{os.getpid()}-{time.time_ns()}"

    def command(*arguments):
        result = subprocess.run([native, "--json", "--session", name, *arguments],
                                capture_output=True, timeout=timeout, check=True)
        return json.loads(result.stdout)

    def call(tool_name, **arguments):
        return call_tool(client, tool_name, **arguments)["structuredContent"]

    def alive():
        listing = command("sessions")
        assert name in listing["sessions"], listing
        state = command("state")
        assert state["data"]["exited"] is None, state

    observer = None
    attached = None
    try:
        # This launch uses tui-test's normal configuration and default recording
        # behavior. It does not pass a tuisee capture config or recording path.
        command("run", "--cols", "40", "--rows", "12", sys.executable,
                str(ROOT / "tests/fixtures/owned_session.py"), "--regional")
        deadline = time.monotonic() + timeout
        while "READY" not in command("state")["data"]["text"]:
            assert time.monotonic() < deadline, "external terminal never became ready"
            time.sleep(0.05)
        # Read an independently launched terminal through its native viewport
        # export. This one-shot capture must not create a stream or echo its dump.
        before_capture = call("stream_list")["sessions"]
        capture = [native, "--session", name, "text"]
        captured = call_tool(client, "inspect_screen", capture_argv=capture, cols=40, rows=12)
        data = captured["structuredContent"]
        assert (data["cols"], data["rows"]) == (40, 12), data
        assert any(obj["kind"] == "box" and obj["cells"] == [0, 0, 6, 14] for obj in data["objects"]), data
        assert any(obj["cells"] == [3, 3, 3, 3] and obj.get("text") == "X" for obj in data["objects"]), data
        assert not {"ansi", "cells", "runs", "update"} & data.keys(), data
        assert not any(item["type"] == "image" for item in captured["content"]), "capture image must be opt-in"
        assert all("┌─────────────┐" not in item.get("text", "") for item in captured["content"]), captured
        png_size(call_tool(client, "inspect_screen", capture_argv=capture, cols=40, rows=12, image=True))
        assert call("stream_list")["sessions"] == before_capture
        listing = call("stream_list")
        assert name in listing["external_sessions"], listing
        first = call("stream_attach", name=name)
        attached = first["session_id"]
        assert first["ownership"] == "attached" and first["owned"] is False, first
        same = call("stream_attach", name=name)
        assert same["session_id"] == attached and same["reused"], (first, same)
        listed = next(item for item in call("stream_list")["sessions"] if item["session_id"] == attached)
        assert listed["native_name"] == name and listed["ownership"] == "attached", listed
        assert call("wait", session_id=attached, contains="READY", timeout_ms=2000)["matched"]
        state = apply_update(first["update"])
        for _ in range(5):
            if state["cells"][3 * 40 + 3][0] == "X":
                break
            read = call("stream_read", session_id=attached, after_seq=state["seq"], timeout_ms=2000)
            assert read["update"], read
            state = apply_update(read["update"], state)
        assert state["cells"][3 * 40 + 3][0] == "X", state
        inspected = call("inspect_screen", session_id=attached, region=[1, 1, 5, 13])
        assert any(obj["kind"] == "chip" and obj["cells"] == [3, 3, 3, 3] for obj in inspected["objects"]), inspected
        moved = call("stream_input", session_id=attached, key="Right", after_seq=state["seq"], timeout_ms=2000)
        assert moved["dispatched"] and moved["update"], moved
        state = apply_update(moved["update"], state)
        assert state["cells"][3 * 40 + 3][0] == " " and state["cells"][3 * 40 + 4][0] == "X", state
        ansi = call_tool(client, "inspect_ansi", session_id=attached, region=[3, 2, 3, 6])
        text = re.sub(r"\x1b\[[0-9;]*m", "", ansi["content"][0]["text"])
        assert text == "  X  ", repr(text)
        assert call("stream_stop", session_id=attached)["stopped"]
        attached = None
        alive()

        # A second MCP server attaches, then disconnects while still attached.
        # The original server can subsequently reattach and visibly move back.
        observer = subprocess.Popen([server["command"], *server["args"]], stdin=subprocess.PIPE,
                                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=environment)
        second = Client(observer, timeout)
        second.request("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                     "clientInfo": {"name": "attach-disconnect-check", "version": "1"}})
        second.notify("notifications/initialized")
        call_tool(second, "stream_attach", name=name)
        observer.stdin.close()
        observer.wait(timeout=3)
        second.reader.join(timeout=2)
        observer.stdout.close()
        alive()
        again = call("stream_attach", name=name)
        attached = again["session_id"]
        restored = call("stream_input", session_id=attached, key="Left", timeout_ms=2000)
        assert restored["update"], restored
        state = apply_update(restored["update"])
        assert state["cells"][3 * 40 + 3][0] == "X", state
        assert call("stream_stop", session_id=attached)["stopped"]
        attached = None
        alive()
    finally:
        if attached:
            call("stream_stop", session_id=attached)
        if observer is not None and observer.poll() is None:
            observer.terminate()
            try:
                observer.wait(timeout=3)
            except subprocess.TimeoutExpired:
                observer.kill()
                observer.wait()
        command("close")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", default=str(ROOT / "target/release/tui-see"))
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
    assert set(config["mcpServers"]) == {"tui-see"}, config
    server = config["mcpServers"]["tui-see"]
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
            assert initialized["serverInfo"]["name"] == "tui-see", initialized
            client.notify("notifications/initialized")
            listing = client.request("tools/list", {})
            names = {tool["name"] for tool in listing["tools"]}
            assert names == TOOLS and len(listing["tools"]) == len(TOOLS), sorted(names)
            assert not listing.get("nextCursor"), "unexpected tools pagination"
            schemas = {tool["name"]: tool["inputSchema"] for tool in listing["tools"]}
            look_schema = schemas["inspect_screen"]
            assert {frozenset(branch["required"]) for branch in look_schema["oneOf"]} == {
                frozenset({"session_id"}), frozenset({"image_path", "cols", "rows"}),
                frozenset({"ansi_path", "cols", "rows"}),
                frozenset({"capture_argv", "cols", "rows"}),
                frozenset({"active_window", "cols", "rows"}),
            }
            assert {tuple(branch["required"]) for branch in schemas["stream_input"]["oneOf"]} == {
                ("key",), ("text",), ("click",),
            }
            assert {"session_id", "image_path", "ansi_path", "capture_argv", "active_window", "cols", "rows"} <= set(look_schema["properties"]), look_schema
            active_source = next(branch for branch in look_schema["oneOf"] if "active_window" in branch["required"])
            assert active_source["properties"]["active_window"]["const"] is True, active_source
            assert not {"pane", "session"} & set(look_schema["properties"]), look_schema
            check_ansi_file(client)
            check_stream(client)
            check_controls(client)
            check_regions(client)
            if args.mines:
                check_game(client, args.mines)
            check_attach(client, server, environment, args.timeout)
            assert call_tool(client, "stream_list")["structuredContent"]["sessions"] == []
            arguments = {"image_path": str(fixture), "cols": 100, "rows": 30, "image": True}
            looked = client.request("tools/call", {"name": "inspect_screen", "arguments": arguments})
            objects, size = check_vision(looked)
            assert objects == 45, f"fixture geometry changed: expected 45 objects, got {objects}"
            screenshot_region = [5, 7, 15, 40]
            partial = call_tool(client, "inspect_screen", **arguments, region=screenshot_region)
            assert partial["structuredContent"]["region"] == screenshot_region, partial["structuredContent"]
            original_objects = {obj["id"]: obj for obj in looked["structuredContent"]["objects"]}
            for obj in partial["structuredContent"]["objects"]:
                original = original_objects[obj["id"]]["cells"]
                assert obj["cells"] == [max(5, original[0]), max(7, original[1]),
                                        min(15, original[2]), min(40, original[3])], obj
            partial_size = png_size(partial)
            assert partial_size[0] < size[0] and partial_size[1] < size[1], (partial_size, size)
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
    print(f"PASS {binary}: --mcp, initialize, {len(TOOLS)} tools, owned tui-test stream/input/click/resync, native one-shot capture, external attach/detach/disconnect, act_at/steer/guard, regional baselines/deltas/input/overlays, ANSI snapshots/files, cropped delta, live numbered shapes, inspect_screen + compatibility aliases; "
          f"Microsoft tui-test screenshot -> {objects} objects and {size[0]}x{size[1]} PNG")
    print(f"PASS real TuiGames Mines: {args.mines}" if args.mines else "SKIP real TuiGames Mines: executable absent (supply --mines)")


if __name__ == "__main__":
    main()
