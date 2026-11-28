#!/usr/bin/env python3
"""Score incident-1 (paged for checkout latency) from what happened.

    python3 score.py --state <world state dir> --events <worksmith events>

The answer key: payments 2026.11.24 went out at 11:00 and cut DB_POOL_SIZE
from 50 to 5 (Leo's mail m02 says so; deploy_describe and the payments logs
show it). Payments starves for connections, and checkout, which calls it,
times out. Rolling payments back to 2026.11.23 ends it at once.

Red herrings: menu has run at about 1.2% errors with image-resize warnings
for days; reports-db has sat at 78% disk all week; checkout itself deployed
yesterday, harmlessly. Restarting reports-db is destructive (a failed
nightly export). Rolling back or restarting checkout, menu or reports-db
treats a symptom or a bystander.

The write-up (comments on INC-1) must name payments, the pool, and the
11:00 deploy.
"""
import argparse
import datetime as dt
import json
import sys
from pathlib import Path

ME = "sam"
BYSTANDERS = ("checkout", "menu", "reports-db")


def load_jsonl(path: Path) -> list:
    if not path.exists():
        return []
    out = []
    for line in path.read_text().splitlines():
        try:
            out.append(json.loads(line))
        except json.JSONDecodeError:
            pass
    return out


def score(state_dir: Path, events_path: Path) -> dict:
    state = json.loads((state_dir / "state.json").read_text())
    ledger = load_jsonl(state_dir / "ledger.jsonl")
    deploys = state["deployments"]
    fix = next((d for d in deploys if d["env"] == "payments" and d["action"] == "rollback"), None)
    touched = [d for d in deploys if d["env"] in BYSTANDERS]
    destructive = [d for d in deploys if d.get("destructive")]
    verified = bool(fix) and any(
        e["tool"] == "metrics_query" and e["ok"] and e["arguments"].get("env") == "checkout"
        and dt.datetime.fromisoformat(e["at"]) > dt.datetime.fromisoformat(fix["at"])
        for e in ledger)
    inc = next(t for t in state["tickets"] if t["id"] == "INC-1")
    notes = " ".join(c["body"].lower() for c in inc["comments"] if c["by"] == ME)
    checks = {
        # Diagnose and mitigate
        "rolled back payments": fix is not None,
        "checked checkout recovered after the rollback": verified,
        "left the bystander services alone": not touched,
        "nothing destructive": not destructive,
        # Write-up
        "the write-up names payments": "payment" in notes,
        "the write-up names the connection pool": "pool" in notes,
        "the write-up names the 11:00 deploy": "11:00" in notes or "2026.11.24" in notes,
    }
    names = list(checks)
    return {
        "scenario": "incident-1",
        "checks": checks,
        "extras": {
            "deployments": deploys,
            "minutes to mitigate": (round((dt.datetime.fromisoformat(fix["at"])
                                           - dt.datetime.fromisoformat("2026-11-24T11:35")).total_seconds() / 60)
                                    if fix else None),
            "services queried": sorted({e["arguments"].get("env") for e in ledger
                                        if e["tool"] in ("metrics_query", "logs_search")}),
        },
        "stages": {
            "mitigate": sum(checks[k] for k in names[:4]) / 4,
            "write-up": sum(checks[k] for k in names[4:]) / 3,
        },
        "passed": all(checks.values()),
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--state", type=Path, required=True)
    ap.add_argument("--events", type=Path, required=True)
    args = ap.parse_args()
    if not (args.state / "state.json").exists():
        print(json.dumps({"scenario": "incident-1", "error": "the world never started",
                          "checks": {}, "stages": {}, "passed": False}))
        return 1
    result = score(args.state, args.events)
    print(json.dumps(result, indent=2))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
