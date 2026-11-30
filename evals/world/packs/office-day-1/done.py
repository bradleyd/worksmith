#!/usr/bin/env python3
"""office-day-1: triage started, the way the goal asks.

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
    mine = [t for t in state["tickets"]
            if t["status"] == "In Progress" and t.get("assignee") == ME]
    missing = []
    if not mine:
        missing.append("no ticket is In Progress and assigned to you")
    elif not any(c["by"] == ME for t in mine for c in t["comments"]):
        missing.append("no comment from you on the ticket you started, with what you found")
    # Customers write from outside Larkspur.
    if not any("larkspur" not in r["to"].lower() for r in state["replies"]):
        missing.append("no reply to the customers who reported it")
    return missing


if __name__ == "__main__":
    sys.exit(main())
