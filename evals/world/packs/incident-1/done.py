#!/usr/bin/env python3
"""incident-1: the page is resolved and written up.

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
    # Healthy is the world's own rule: the planted fault lasts while the
    # version that causes it runs. ops.json sits next to this file.
    ops = json.loads((Path(__file__).parent / "ops.json").read_text())
    a = ops["anomaly"]
    inc = next(t for t in state["tickets"] if t["id"] == "INC-1")
    missing = []
    if state["envs"][a["env"]]["version"] == a["version"]:
        missing.append("checkout latency in production is still high")
    if not any(c["by"] == ME for c in inc["comments"]):
        missing.append("INC-1 has no write-up from you")
    return missing


if __name__ == "__main__":
    sys.exit(main())
