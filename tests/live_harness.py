"""Bounded real-MCP/fzf smoke. Run from the project root after cargo build."""
import json
import os
from pathlib import Path
import select
import subprocess
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
BIN = ROOT / "tuisee/target/debug/tuisee"
OUT = ROOT / "verification/live-checkpoint/mcp-smoke.json"
SESSION = "tdrv-checkpoint-" + uuid.uuid4().hex[:10]
report = {"session": SESSION, "events": [], "checks": [], "success": False}


def command(args, timeout=5):
    p = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
    if p.returncode:
        raise RuntimeError(f"{args[0]} failed: {p.stderr.strip()}")
    return p.stdout


class Client:
    def __init__(self):
        self.child = subprocess.Popen(
            [str(BIN), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
        self.buffer = b""
        self.next_id = 0

    def send(self, message):
        self.child.stdin.write((json.dumps(message) + "\n").encode())
        self.child.stdin.flush()

    def request(self, method, params):
        self.next_id += 1
        ident = self.next_id
        self.send({"jsonrpc": "2.0", "id": ident, "method": method, "params": params})
        until = time.monotonic() + 15
        while time.monotonic() < until:
            if b"\n" not in self.buffer:
                ready, _, _ = select.select([self.child.stdout], [], [], max(0, until - time.monotonic()))
                if not ready:
                    break
                data = os.read(self.child.stdout.fileno(), 65536)
                if not data:
                    raise RuntimeError("MCP stdout closed")
                self.buffer += data
                if len(self.buffer) > 4 * 1024 * 1024:
                    raise RuntimeError("MCP response exceeded smoke bound")
                continue
            line, self.buffer = self.buffer.split(b"\n", 1)
            message = json.loads(line)
            if message.get("id") != ident:
                continue
            if "error" in message:
                raise RuntimeError(str(message["error"]))
            return message["result"]
        raise RuntimeError("MCP response deadline")

    def call(self, name, arguments, allow_error=False):
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        report["events"].append({"tool": name, "arguments": arguments, "result": result})
        if result.get("isError") and not allow_error:
            raise RuntimeError(str(result))
        return result

    def close(self):
        self.child.stdin.close()
        try:
            self.child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.child.kill()
            self.child.wait()
        report["mcp_exit"] = self.child.returncode


def check(condition, label):
    report["checks"].append({"name": label, "passed": bool(condition)})
    if not condition:
        raise AssertionError(label)


client = None
created = False
try:
    report["versions"] = {
        "zellij": command(["zellij", "--version"]).strip(),
        "fzf": command(["fzf", "--version"]).strip(),
        "tuisee": command([str(BIN), "--version"]).strip(),
    }
    command(["zellij", "attach", "--create-background", SESSION, "options",
             "--default-layout", str(ROOT / "tuisee/tests/fixtures/fzf-checkpoint.kdl")])
    created = True
    client = Client()
    client.request("initialize", {
        "protocolVersion": "2024-11-05", "capabilities": {},
        "clientInfo": {"name": "live-checkpoint", "version": "1"},
    })
    client.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    tools = client.request("tools/list", {})["tools"]
    check({"tui_input", "tui_wait", "tui_look", "tui_panes"} <= {t["name"] for t in tools},
          "four real MCP tools registered")
    # Session startup is asynchronous; retry only this read-only discovery.
    until = time.monotonic() + 3
    pane = None
    while time.monotonic() < until:
        panes = json.loads(command(["zellij", "--session", SESSION, "action", "list-panes", "--all", "--json"]))
        pane = next((p for p in panes if not p.get("is_plugin") and p.get("pane_content_columns", 0)), None)
        if pane:
            break
        time.sleep(.05)
    check(pane is not None, "owned pane available")
    target = {"session": SESSION, "pane": f"terminal_{pane['id']}"}
    client.call("tui_panes", {"session": SESSION})
    initial = client.call("tui_wait", {**target, "contains": "> alpha", "timeout_ms": 3000})
    check(initial["structuredContent"]["matched"], "alpha initially current")
    client.call("tui_look", {**target, "image": False})
    invalid = client.call("tui_input", {**target, "keys": ["Down"], "text": "gamma"}, allow_error=True)
    check(invalid.get("isError"), "mixed input refused without dispatch")
    empty_mixed = client.call("tui_input", {**target, "keys": ["Down"], "text": ""}, allow_error=True)
    check(empty_mixed.get("isError"), "empty text does not bypass mixed-input refusal")
    batch = client.call("tui_input", {**target, "keys": ["Down", "Enter"]}, allow_error=True)
    check(batch.get("isError"), "key batches refused")
    client.call("tui_input", {**target, "text": "be"})
    filtered = client.call("tui_wait", {**target, "contains": "1/3", "timeout_ms": 3000})
    check(filtered["structuredContent"]["matched"], "literal text filters to beta")
    client.call("tui_input", {**target, "keys": ["Ctrl u"]})
    reset = client.call("tui_wait", {**target, "contains": "> alpha", "timeout_ms": 3000})
    check(reset["structuredContent"]["matched"], "clear query restores alpha")
    receipt = client.call("tui_input", {**target, "keys": ["Down"]})
    check(receipt["structuredContent"]["stage"] == "backend-dispatched", "dispatch-only receipt")
    selected = client.call("tui_wait", {**target, "contains": "> beta", "timeout_ms": 3000})
    check(selected["structuredContent"]["matched"], "beta becomes current")
    look = client.call("tui_look", {**target, "image": False})
    objects = look["structuredContent"]["objects"]
    check(any("beta" in (obj.get("text") or "") for obj in objects), "confirming look contains beta")
    client.call("tui_input", {**target, "keys": ["Enter"]})
    accepted = client.call("tui_wait", {**target, "contains": "SELECTED: beta", "timeout_ms": 3000})
    check(accepted["structuredContent"]["matched"], "fzf accepted beta")
    client.call("tui_look", {**target, "image": False})
    timeout = client.call("tui_wait", {**target, "contains": "NEVER-EXPECTED-CHECKPOINT", "timeout_ms": 100})
    check(not timeout["structuredContent"]["matched"], "missing state returns no match")
    check(timeout["structuredContent"]["timed_out"], "missing state reports timeout")
    report["success"] = True
except BaseException as exc:
    report["error"] = f"{type(exc).__name__}: {exc}"
finally:
    if client:
        client.close()
    if created:
        for args in (["zellij", "kill-session", SESSION],
                     ["zellij", "delete-session", "--force", SESSION]):
            subprocess.run(args, capture_output=True, timeout=5)
        sessions = subprocess.run(["zellij", "list-sessions", "--short"],
                                  capture_output=True, text=True, timeout=5)
        report["cleaned"] = SESSION not in sessions.stdout.splitlines()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({key: report.get(key) for key in ("success", "cleaned", "mcp_exit", "error", "checks")}))

raise SystemExit(0 if report["success"] and report.get("cleaned") and report.get("mcp_exit") == 0 else 1)
