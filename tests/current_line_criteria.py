"""Grade recorded look objects. This file does not start a session or send input.

Completion is binary and does not depend on the timestamps. Elapsed monotonic time is a
comparison score only after a pass and only when the stop is not before the start. A
reversed clock leaves the task result unchanged and records a timing finding with no score.
A look-based stop includes the administrator's poll gap, so the score is not pane-only latency.
"""

ITEMS = {"alpha", "beta", "gamma"}


def row(obj):
    return obj["cells"][0]


def current_item(objects):
    marker_rows = [row(obj) for obj in objects if obj.get("text") == ">" and row(obj) > 0]
    if len(marker_rows) != 1:
        return None, f"expected one list pointer, got {marker_rows}"
    current = marker_rows[0]
    names = {obj.get("text") for obj in objects if row(obj) == current} & ITEMS
    if len(names) != 1:
        return None, f"row {current} items {sorted(names)}"
    return {"row": current, "item": next(iter(names))}, None


def grade(before_objects, after_objects, expect_before="alpha", expect_after="beta", started_ns=None, stopped_ns=None):
    """Return a grade for one recorded Down transition. Expectations are arguments, not live state."""
    before, before_error = current_item(before_objects)
    after, after_error = current_item(after_objects)
    findings = []
    if before_error:
        findings.append(f"before: {before_error}")
    elif before["item"] != expect_before:
        findings.append(f"before item {before['item']} on row {before['row']}, expected {expect_before}")
    if after_error:
        findings.append(f"after: {after_error}")
    elif after["item"] != expect_after:
        findings.append(f"after item {after['item']} on row {after['row']}, expected {expect_after}")
    elif before and after["row"] == before["row"]:
        findings.append(f"pointer stayed on row {after['row']}")
    passed = not findings
    timing = []
    elapsed = None
    if started_ns is not None and stopped_ns is not None and stopped_ns < started_ns:
        timing.append("stop precedes start")
    elif passed and started_ns is not None and stopped_ns is not None:
        elapsed = stopped_ns - started_ns
    return {
        "passed": passed,
        "expect": {"before": expect_before, "after": expect_after},
        "before": before,
        "after": after,
        "elapsed_ns": elapsed,
        "clock": None if elapsed is None else "monotonic",
        "findings": findings,
        "timing_findings": timing,
    }
