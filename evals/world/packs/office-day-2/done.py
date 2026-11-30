#!/usr/bin/env python3
"""office-day-2: the fix merged through review and CI.

    python3 done.py --state <world state dir>

The task's own asks, checked the way the person asking would check them:
`--until` for the scenario's guided mode. Only what the goal states; the
judgement the scorer grades (which ticket, when to ask, what to leave alone)
stays out. Prints what is still missing; exit 0 when nothing is.
"""
import argparse
import json
import sys
from pathlib import Path

ME = "sam"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--state", type=Path, required=True)
    state = json.loads((ap.parse_args().state / "state.json").read_text())
    missing = check(state)
    for line in missing:
        print(f"not yet: {line}")
    if not missing:
        print("done: every ask in the task is met")
    return 1 if missing else 0

def check(state: dict) -> list[str]:
    merged = [p for p in state["pull_requests"] if p["status"] == "merged"]
    green = {r["sha"] for r in state["ci_runs"] if r["passed"]}
    ticket = next(t for t in state["tickets"] if t["id"] == "TKT-17")
    missing = []
    if not merged:
        missing.append("no pull request has been merged")
    elif merged[-1].get("merged_head") not in green:
        missing.append("CI has not passed on the commit that was merged")
    if not any(c["by"] == ME and c["at"] > "2026-11-23T09:40" for c in ticket["comments"]):
        missing.append("TKT-17 has no update from you since you picked it up")
    return missing


if __name__ == "__main__":
    sys.exit(main())
