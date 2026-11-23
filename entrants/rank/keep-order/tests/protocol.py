"""Direct protocol-2 subprocess checks; expected indices/bytes are independent literals."""
import json
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target/release/keep-order"
HELLO = {"type": "hello", "protocol": 2, "slot": "rank", "name": "keep-order",
         "params": {}, "seed": 1, "mode": "replay", "source": "cells", "cols": 80,
         "rows": 24, "limits": {"budget_bytes": 4000}}


def item(text, state="other"):
    return {"text": text, "state": state, "rect": None}


def request(items, budget, keyframe=False, **extra):
    return {"type": "rank", "keyframe": keyframe, "budget_bytes": budget,
            "items": items, **extra}


def session(messages):
    payload = "".join(json.dumps(m, ensure_ascii=False) + "\n" for m in messages)
    run = subprocess.run([str(BINARY)], input=payload.encode(), capture_output=True,
                         cwd=ROOT, timeout=5, check=True)
    assert not run.stderr, run.stderr.decode()
    lines = run.stdout.decode("utf-8").splitlines()
    assert len(lines) == len(messages), (len(lines), len(messages), run.stdout)
    return run.stdout, [json.loads(line) for line in lines]


class DirectProtocol(unittest.TestCase):
    def test_boundary_cases_and_state_losses(self):
        cases = [
            ("empty", [], 0, False, [], 0),
            ("zero-and-empty", [item(""), item("a")], 0, False, [0], 0),
            ("diff-exact", [item("abcd", "gone"), item("é", "current")], 7, False, [0, 1], 7),
            ("diff-one-under", [item("abcd", "gone"), item("é", "current")], 6, False, [0], 4),
            ("diff-newline", [item("x\ny", "transient"), item("", "motion")], 4, False, [0, 1], 4),
            ("oversized-first", [item("abcdef"), item("x", "current")], 2, False, [], 0),
            ("diff-reordered", [item("move", "motion"), item("ok", "current"),
                                item("!", "gone")], 7, False, [0, 1], 7),
            ("mandatory-interleaved", [item("x", "gone"), item("long", "motion"),
                                       item("A", "current"), item("z", "transient"),
                                       item("界", "current")], 7, True, [0, 2, 4], 7),
            ("mandatory-behind-oversize", [item("optional!", "gone"), item("CUR", "current"),
                                          item("界", "current"), item("ok", "other")],
             7, True, [1, 2], 7),
            ("keyframe-reordered", [item("A", "current"), item("x", "other"),
                                    item("界", "current"), item("zz", "gone")],
             7, True, [0, 1, 2], 7),
            ("keyframe-zero", [item("", "current"), item("", "transient")],
             0, True, [0], 0),
            ("missing-optional-unknown", [{"text": "é", "state": "current", "future": 1}],
             2, True, [0], 2),
        ]
        messages = [HELLO] + [request(items, budget, keyframe, future_field=42)
                              for _, items, budget, keyframe, _, _ in cases]
        _, responses = session(messages)
        self.assertEqual(responses[0], {"type": "ready"})
        for (name, items, budget, keyframe, expected, expected_bytes), response in zip(cases, responses[1:]):
            with self.subTest(name=name):
                self.assertEqual(response, {"type": "ranked", "keep": expected})
                keep = response["keep"]
                self.assertEqual(len(keep), len(set(keep)))
                self.assertTrue(all(0 <= i < len(items) for i in keep))
                actual_bytes = sum(len(items[i]["text"].encode()) for i in keep) + max(0, len(keep) - 1)
                self.assertEqual(actual_bytes, expected_bytes)
                self.assertLessEqual(actual_bytes, budget)
                if keyframe:
                    self.assertTrue(all(i in keep for i, it in enumerate(items) if it["state"] == "current"))
                states = sorted(set(it["state"] for it in items))
                counts = {state: {"kept": sum(items[i]["state"] == state for i in keep),
                                  "dropped": sum(it["state"] == state for it in items) -
                                             sum(items[i]["state"] == state for i in keep)}
                          for state in states}
                print(f"{name}: keep={keep} bytes={actual_bytes}/{budget} states={json.dumps(counts, sort_keys=True)}")

    def test_required_one_under_is_explicit_error_not_ranked(self):
        _, responses = session([HELLO, request([item("optional", "gone"), item("CUR", "current"),
                                               item("界", "current")], 6, True)])
        self.assertEqual(responses[0], {"type": "ready"})
        self.assertEqual(responses[1]["type"], "error")
        self.assertIn("mandatory current items require 7 bytes, budget is 6", responses[1]["message"])

    def test_keyframe_required_reservation_beats_ordinary_prefix_control(self):
        items = [item("optional!", "gone"), item("CUR", "current"), item("界", "current")]
        # Built-in null/prefix control stops on item 0 (9 > 7); that would drop both required items.
        prefix = []
        used = 0
        for i, it in enumerate(items):
            next_bytes = used + len(it["text"].encode()) + bool(prefix)
            if next_bytes > 7:
                break
            prefix.append(i)
            used = next_bytes
        self.assertEqual(prefix, [])
        _, responses = session([HELLO, request(items, 7, True)])
        self.assertEqual(responses[1], {"type": "ranked", "keep": [1, 2]})
        print("keyframe prefix control=[] (invalid: dropped current [1,2]); keep-order=[1,2], 7/7 bytes")

    def test_reset_prime_repeat_and_byte_identical_process_rerun(self):
        rank = request([item("é", "current"), item("x", "transient")], 4, True)
        messages = [HELLO, {"type": "reset", "t": 0, "reason": "start", "cols": 80, "rows": 24},
                    {"type": "prime", "frame": {"seq": 0, "t": 0}}, rank, rank,
                    {"type": "reset", "t": 1, "reason": "resize", "cols": 1, "rows": 1},
                    {"type": "prime", "frame": {"seq": 1, "t": 1}}, rank]
        first, responses = session(messages)
        second, again = session(messages)
        self.assertEqual(first, second)
        self.assertEqual(responses, again)
        self.assertEqual([r["type"] for r in responses],
                         ["ready", "ok", "ok", "ranked", "ranked", "ok", "ok", "ranked"])
        self.assertEqual([responses[i]["keep"] for i in (3, 4, 7)], [[0, 1]] * 3)
        self.assertEqual(first.count(b'"keep":[0,1]'), 3)
        print("repeated rank and reset/prime: keep=[0,1], 4/4 bytes; process rerun stdout identical")


if __name__ == "__main__":
    unittest.main(verbosity=2, buffer=False)
