#!/usr/bin/env python3
"""Check --mcp, the stdio protocol, and vision against a Microsoft tui-test capture."""

import argparse
import base64
import json
import os
from pathlib import Path
import queue
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time


TOOLS = {"inspect_screenshot", "stream_start", "stream_read", "stream_stop"}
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


def check_stream(client):
    def call(name, **arguments):
        response = client.request("tools/call", {"name": name, "arguments": arguments})
        assert not response.get("isError", False), response
        return response["structuredContent"]

    # The target changes one styled cell and stays alive for explicit cleanup.
    target = "import sys,time;print('screen baseline',flush=True);time.sleep(.5);sys.stdout.write('\\x1b[1;1H\\x1b[31mR');sys.stdout.flush();time.sleep(10)"
    first = call("stream_start", argv=[sys.executable, "-c", target], cols=40, rows=8)
    session_id = first["session_id"]
    try:
        assert first["update"]["type"] == "keyframe", first
        seq = first["seq"]
        for _ in range(5):
            result = call("stream_read", session_id=session_id, after_seq=seq, timeout_ms=2000)
            assert result["update"], result
            seq = result["seq"]
            if result["update"]["type"] == "delta":
                break
        else:
            raise AssertionError("expected a sparse screen change")
        baseline = call("stream_read", session_id=session_id, timeout_ms=0)
        assert baseline["update"]["type"] == "keyframe" and baseline["seq"] == seq, baseline
    finally:
        assert call("stream_stop", session_id=session_id)["stopped"]


def check_vision(result):
    assert not result.get("isError", False), result
    data = result["structuredContent"]
    assert (data["cols"], data["rows"]) == (100, 30), data
    assert isinstance(data["objects"], list) and data["objects"], "no geometric objects"
    images = [item for item in result["content"] if item["type"] == "image"]
    assert len(images) == 1 and images[0]["mimeType"] == "image/png", "missing PNG overlay"
    png = base64.b64decode(images[0]["data"], validate=True)
    assert png.startswith(b"\x89PNG\r\n\x1a\n") and png[12:16] == b"IHDR", "invalid PNG"
    width, height = struct.unpack(">II", png[16:24])
    assert width > 0 and height > 0, "empty PNG"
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
            look_schema = next(tool["inputSchema"] for tool in listing["tools"] if tool["name"] == "inspect_screenshot")
            assert {"image_path", "cols", "rows"} <= set(look_schema["required"]), look_schema
            assert not {"pane", "session"} & set(look_schema["properties"]), look_schema
            check_stream(client)
            arguments = {"image_path": str(fixture), "cols": 100, "rows": 30, "image": True}
            looked = client.request("tools/call", {"name": "inspect_screenshot", "arguments": arguments})
            objects, size = check_vision(looked)
            assert objects == 45, f"fixture geometry changed: expected 45 objects, got {objects}"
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
    print(f"PASS {binary}: --mcp, initialize, {len(TOOLS)} tools, owned tui-test stream, inspect_screenshot + compatibility aliases; "
          f"Microsoft tui-test screenshot -> {objects} objects and {size[0]}x{size[1]} PNG")


if __name__ == "__main__":
    main()
