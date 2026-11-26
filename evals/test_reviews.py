"""The review tally reads what the reviewer and the agent recorded.

    python3 -m unittest discover -s evals -p test_reviews.py
"""
import json
import tempfile
import unittest
from pathlib import Path

import reviews as R


def ev(ts, **data):
    return {"type": "event", "ts": ts, "data": data}


def session(path: Path, *entries):
    path.parent.mkdir(parents=True, exist_ok=True)
    meta = {"type": "meta", "ts": 0, "data": {"cwd": "/Users/x/togmoro"}}
    path.write_text("\n".join(json.dumps(e) for e in (meta, *entries)) + "\n")


class TallyTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_recorded_verdicts_are_counted_and_skips_explained(self):
        session(
            self.root / "a" / "transcript.jsonl",
            ev(1, type="user_message", text="add refunds"),
            ev(2, type="nudge", reason="review (inkling): 2 finding(s) (1 dropped: no line number)\n"
                                       "- src/refund.swift:12: never saved\n"
                                       "- src/refund.swift:40: wrong rounding"),
            ev(3, type="tool_call", name="edit", arguments='{"path": "src/refund.swift"}'),
            ev(4, type="model_metrics", purpose="agent", completion_tokens=900),
            ev(5, type="nudge", reason="review outcome: 1 fixed, 0 partly fixed, 1 rejected, 0 unanswered"),
            ev(6, type="turn_complete", outcome="done"),
            ev(7, type="user_message", text="commit it"),
            ev(8, type="nudge", reason="review: nothing to check — this turn changed no project files"),
            ev(9, type="turn_complete", outcome="done"),
        )
        records = R.reviews_in(self.root / "a" / "transcript.jsonl")
        self.assertEqual([r["kind"] for r in records], ["revise", "skipped"])
        first = records[0]
        self.assertEqual(first["dropped"], 1)
        self.assertEqual(first["outcome_counts"], {"fixed": 1, "partly": 0, "rejected": 1, "unanswered": 0})
        self.assertEqual(first["follow_tokens"], 900)
        self.assertTrue(all(f["located"] for f in first["findings"]))
        text = R.report(records)
        self.assertIn("agent's verdicts (1 review(s)): 1 fixed, 0 partly fixed, 1 rejected", text)
        self.assertIn("nothing to check", text)
        self.assertNotIn("older reviews", text)

    def test_paths_match_from_the_end(self):
        self.assertTrue(R.touched("togmoro/App/RootView.swift", "/Users/x/togmoro/togmoro/App/RootView.swift"))
        self.assertFalse(R.touched("togmoro/App/RootView.swift", "togmoro/App/Notifications.swift"))
        self.assertEqual(R.finding_path("`a/b.swift:12`: x"), "a/b.swift")
        self.assertEqual(R.finding_path("a/b.swift: no line"), "a/b.swift")


if __name__ == "__main__":
    unittest.main()
