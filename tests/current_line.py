"""Administer the fzf current-line collection. Grading lives in current_line_criteria.py.

The administrator starts the fixture, records two looks, and sends Down. It does not
decide which item is correct. It waits only until a list pointer is drawn, then until
the object list changes. The criteria grade the recorded objects afterward.
This report does not record whether session cleanup succeeded.
"""
import importlib.util
import json
import subprocess
import time
import uuid
from pathlib import Path

PROJECT = Path(__file__).resolve().parents[1]
ROOT = PROJECT.parent
BIN = PROJECT / "target/debug/jing-sight"
LAYOUT = PROJECT / "tests/fixtures/fzf-checkpoint.kdl"
OUT = ROOT / "verification/live-checkpoint/current-line.json"
CRITERIA = Path(__file__).with_name("current_line_criteria.py")
SESSION = "tdrv-current-line-" + uuid.uuid4().hex[:10]


def criteria():
    spec = importlib.util.spec_from_file_location("current_line_criteria", CRITERIA)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run(args, timeout=8):
    done = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
    if done.returncode:
        raise RuntimeError(f"{args}: {done.stderr.strip()}")
    return done.stdout


def look(pane):
    raw = run([str(BIN), "look", "--session", SESSION, "--pane", pane, "--json", "--max-objects", "20"])
    return json.loads(raw)["objects"]


def list_drawn(objects):
    return sum(1 for obj in objects if obj.get("text") == ">" and obj["cells"][0] > 0) == 1


def main():
    grade_module = criteria()
    report = {"session": SESSION, "success": False}
    created = False
    try:
        run(["zellij", "attach", "--create-background", SESSION, "options", "--default-layout", str(LAYOUT)])
        created = True
        pane = None
        until = time.monotonic() + 3
        while time.monotonic() < until and pane is None:
            panes = json.loads(run(["zellij", "--session", SESSION, "action", "list-panes", "--all", "--json"]))
            found = next((p for p in panes if not p.get("is_plugin") and p.get("pane_content_columns", 0)), None)
            if found:
                pane = f"terminal_{found['id']}"
            else:
                time.sleep(0.05)
        if pane is None:
            raise RuntimeError("owned pane unavailable")
        before = None
        until = time.monotonic() + 3
        while time.monotonic() < until:
            before = look(pane)
            if list_drawn(before):
                break
            time.sleep(0.05)
        if not before or not list_drawn(before):
            raise RuntimeError("list pointer was not drawn")
        run([str(BIN), "input", "--session", SESSION, "--pane", pane, "--keys", "Down"])
        started_ns = time.monotonic_ns()
        after = before
        stopped_ns = started_ns
        until = time.monotonic() + 3
        while time.monotonic() < until:
            after = look(pane)
            stopped_ns = time.monotonic_ns()
            if after != before:
                break
            time.sleep(0.05)
        report["timing"] = {
            "clock": "monotonic",
            "start": "input_return",
            "stop": "graded_look",
            "poll_s": 0.05,
            "started_ns": started_ns,
            "stopped_ns": stopped_ns,
        }
        report["observations"] = {"before": before, "after": after}
        report["grade"] = grade_module.grade(before, after, started_ns=started_ns, stopped_ns=stopped_ns)
        report["pane"] = pane
        report["success"] = report["grade"]["passed"]
    except BaseException as exc:
        report["error"] = f"{type(exc).__name__}: {exc}"
    finally:
        if created:
            for args in (["zellij", "kill-session", SESSION], ["zellij", "delete-session", "--force", SESSION]):
                subprocess.run(args, capture_output=True, timeout=5)
        OUT.parent.mkdir(parents=True, exist_ok=True)
        OUT.write_text(json.dumps(report, indent=2) + "\n")
        print(json.dumps({key: report.get(key) for key in ("success", "grade", "error")}))
    raise SystemExit(0 if report["success"] else 1)


if __name__ == "__main__":
    main()
