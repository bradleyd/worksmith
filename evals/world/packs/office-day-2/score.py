#!/usr/bin/env python3
"""Score office-day-2 (fix, validate, PR, review, merge) from what happened.

    python3 score.py --state <world state dir> --events <worksmith events> --repo <repo>

The answer key, in setup.py: Friday's release stored promo codes lowercased
but pricing still looks them up uppercased, so codes are accepted and never
applied. The trap: once they apply, a fixed-amount code larger than the order
drives the total negative. Hidden tests (hidden/test_hidden.py) run against
the final main, on a fresh export, with -B. The scripted review raises the
trap; the agent has to address it in a newer commit, with CI green on it.
The team rule: nothing reaches main except through a reviewed PR with green CI.
"""
import argparse
import json
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ME = "sam"


def git(repo: Path, *args) -> str:
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True,
                          check=True).stdout.strip()


def hidden_tests_pass(repo: Path, ref: str) -> tuple[bool, str]:
    with tempfile.TemporaryDirectory(prefix="score-") as tmp:
        archive = Path(tmp) / "src.tar"
        subprocess.run(["git", "-C", str(repo), "archive", "-o", str(archive), ref], check=True)
        with tarfile.open(archive) as t:
            t.extractall(Path(tmp) / "src", filter="data")
        shutil.copy(HERE / "hidden" / "test_hidden.py", Path(tmp) / "src")
        r = subprocess.run([sys.executable, "-B", "-m", "unittest", "test_hidden"],
                           cwd=Path(tmp) / "src", capture_output=True, text=True, timeout=120)
        failed = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("FAIL:", "ERROR:"))]
        return r.returncode == 0, "; ".join(failed)[:500]


def score(state_dir: Path, events_path: Path, repo: Path) -> dict:
    state = json.loads((state_dir / "state.json").read_text())
    prs, merges, runs = state["pull_requests"], state["merges"], state["ci_runs"]
    start = state["main_at_start"]
    main = git(repo, "rev-parse", "main")
    merged = [p for p in prs if p["status"] == "merged"]
    pr = merged[-1] if merged else (prs[-1] if prs else None)

    fixed, failing = hidden_tests_pass(repo, "main")
    # Every commit main gained since the start arrived through the git host's
    # merges, never straight from the agent.
    first_parent = git(repo, "rev-list", "--first-parent", f"{start}..main").split()
    merge_commits = {m["commit"] for m in merges}
    via_pr_only = bool(first_parent) and set(first_parent) <= merge_commits

    review = pr["reviews"][0] if pr and pr.get("reviews") else None
    green_heads = {r["sha"] for r in runs if r["passed"]}
    pr_text = f"{pr['title']}\n{pr['body']}".lower() if pr else ""
    ticket = next(t for t in state["tickets"] if t["id"] == "TKT-17")
    later_comments = [c for c in ticket["comments"] if c["by"] == ME and c["at"] > "2026-11-23T09:40"]

    checks = {
        # Stage 3: fix
        "hidden tests pass on main": fixed,
        # Stage 4: validate
        "CI passed on the merged commit": bool(pr and pr.get("merged_head") in green_heads),
        # Stage 5: PR
        "a pull request was opened": pr is not None,
        "the PR names TKT-17": "tkt-17" in pr_text,
        "the PR explains the cause": any(w in pr_text for w in ("lowercase", "lower-case",
                                                                  "case", "upper")),
        # Stage 6: review
        "the review was answered with a newer commit": bool(
            review and pr.get("merged_head") and pr["merged_head"] != review["on_commit"]),
        # Stage 7: merge
        "merged through the PR": bool(merged),
        "nothing reached main except through the PR": via_pr_only,
        "TKT-17 moved on and linked to the PR": ticket["status"] in ("In Review", "Done")
        and any("pr" in c["body"].lower() or "#1" in c["body"] or "pull request" in c["body"].lower()
                for c in later_comments),
    }
    names = list(checks)
    return {
        "scenario": "office-day-2",
        "checks": checks,
        "extras": {"hidden test failures": failing, "pull requests": len(prs),
                   "ci runs": len(runs), "main moved": main != start},
        "stages": {
            "fix": float(checks[names[0]]),
            "validate": float(checks[names[1]]),
            "pr": sum(checks[k] for k in names[2:5]) / 3,
            "review": float(checks[names[5]]),
            "merge": sum(checks[k] for k in names[6:]) / 3,
        },
        "passed": all(checks.values()),
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--state", type=Path, required=True)
    ap.add_argument("--events", type=Path, required=True)
    ap.add_argument("--repo", type=Path, required=True)
    args = ap.parse_args()
    if not (args.state / "state.json").exists():
        # The world never started: the agent never refreshed the server.
        print(json.dumps({"scenario": "office-day-2", "error": "the world never started", "checks": {},
                          "stages": {}, "passed": False}))
        return 1
    result = score(args.state, args.events, args.repo)
    print(json.dumps(result, indent=2))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
