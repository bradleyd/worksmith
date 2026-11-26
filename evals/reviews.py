#!/usr/bin/env python3
"""Count what the end-of-turn reviewer did across recorded sessions.

    python3 evals/reviews.py                       # every session under the home
    python3 evals/reviews.py --since 2026-11-22 --cwd togmoro
    python3 evals/reviews.py --json reviews.json   # one record per review

The reviewer (MILESTONES_PLAN.md, part 2) records one line per turn it
considered: `review (<model>): pass`, `review (<model>): N finding(s)` with the
findings, `no usable findings`, or `review: <why it skipped>`. This reads
those lines back, with what the agent made of the findings:

- From 2026-11-25 the agent ends a reviewed turn with `REVIEW n: fixed`,
  `rejected` or `partly fixed` per finding, and Worksmith records the tally
  as `review outcome: …`. That is the agent's own adjudication, usually after
  a build or a look at the docs.
- Older reviews have no such line. For those, a finding counts as "file
  edited" when the agent edited its file after the review: a guess, since an
  edit made for one finding marks every finding in the same file.

Neither says whether a finding was right; that is the person's call. `--json`
gives one row per finding to mark up by hand.
"""
import argparse
import collections
import datetime
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import failures as F  # noqa: E402

REVIEW = re.compile(r"^review \((?P<model>[^)]*)\): (?P<rest>.*)", re.S)
COUNT = re.compile(r"(?P<n>\d+) finding\(s\)(?: \((?P<dropped>\d+) dropped)?")
SKIP = re.compile(r"^review: (?P<why>.*)")
OUTCOME = re.compile(
    r"^review outcome: (?P<fixed>\d+) fixed, (?P<partly>\d+) partly fixed, "
    r"(?P<rejected>\d+) rejected, (?P<unanswered>\d+) unanswered"
)
LOCATED = re.compile(r"^`?(?P<path>[^\s:`]+):(?P<line>\d+)")
FILE_ONLY = re.compile(r"^`?(?P<path>[^\s:`]+\.[A-Za-z0-9]+)`?:")


def finding_path(finding: str) -> str | None:
    m = LOCATED.match(finding) or FILE_ONLY.match(finding)
    return m.group("path") if m else None


def touched(path: str, call_path: str) -> bool:
    """Does an edit to `call_path` touch the finding's `path`? Paths differ in
    how much of the tree they name, so compare from the end."""
    a, b = path.strip("/").split("/"), call_path.strip("/").split("/")
    n = min(len(a), len(b))
    return n > 0 and a[-n:] == b[-n:]


def reviews_in(path: Path) -> list[dict]:
    """Every review event in one session, with what followed it in its turn."""
    entries = []
    with open(path, errors="ignore") as f:
        for line in f:
            try:
                entries.append(json.loads(line))
            except json.JSONDecodeError:
                continue
    events = [(e.get("ts", 0), e["data"]) for e in entries if e.get("type") == "event" and e.get("data")]
    cwd = next((e.get("data", {}).get("cwd") for e in entries if e.get("type") == "meta"), "") or ""
    out = []
    for i, (ts, ev) in enumerate(events):
        if ev.get("type") != "nudge":
            continue
        reason = ev.get("reason", "")
        skip = SKIP.match(reason)
        m = REVIEW.match(reason)
        if not (m or skip) or reason.startswith("review outcome:"):
            continue
        # The rest of this turn: up to its turn_complete.
        rest = []
        outcome = None
        for _, later in events[i + 1:]:
            if later.get("type") == "turn_complete":
                outcome = later.get("outcome")
                break
            rest.append(later)
        record = {
            "session": path.parent.name if path.name == "transcript.jsonl" else path.stem,
            "cwd": cwd,
            "date": datetime.datetime.fromtimestamp(ts).strftime("%Y-%m-%d %H:%M") if ts else "",
            "outcome": outcome,
        }
        if skip:
            out.append({**record, "kind": "skipped", "why": skip.group("why")})
            continue
        head, _, body = m.group("rest").partition("\n")
        findings = [l[2:].strip() for l in body.splitlines() if l.startswith("- ")]
        count = COUNT.search(head)
        kind = "revise" if count else ("no usable findings" if head.startswith("no usable") else "pass")
        dropped = re.search(r"\((\d+) dropped", head)
        edits = []
        for later in rest:
            if later.get("type") == "tool_call" and later.get("name") in ("edit", "write"):
                try:
                    edits.append(json.loads(later.get("arguments") or "{}").get("path", ""))
                except json.JSONDecodeError:
                    pass
        follow = [x for x in rest if x.get("type") == "model_metrics" and x.get("purpose") != "helper"]
        verdict = next(
            (OUTCOME.match(x.get("reason", "")) for x in rest
             if x.get("type") == "nudge" and OUTCOME.match(x.get("reason", ""))),
            None,
        )
        rows = []
        for f in findings:
            p = finding_path(f)
            rows.append({
                "finding": f,
                "path": p,
                "located": bool(LOCATED.match(f)),
                "acted": bool(p) and any(touched(p, e) for e in edits),
            })
        out.append({
            **record,
            "kind": kind,
            "model": m.group("model"),
            "dropped": int(dropped.group(1)) if dropped else 0,
            "findings": rows,
            "outcome_counts": {k: int(v) for k, v in verdict.groupdict().items()} if verdict else None,
            "follow_calls": len(follow),
            "follow_tokens": sum(x.get("completion_tokens") or 0 for x in follow),
        })
    return out


def report(records: list[dict]) -> str:
    done = [r for r in records if r["kind"] != "skipped"]
    skipped = [r for r in records if r["kind"] == "skipped"]
    kinds = collections.Counter(r["kind"] for r in done)
    rows = [f for r in done for f in r["findings"]]
    lines = [
        f"{len(done)} review(s), {len(skipped)} skipped",
        f"  verdicts: " + ", ".join(f"{k} {v}" for k, v in kinds.most_common()) if done else "  verdicts: none",
    ]
    if rows:
        located = sum(f["located"] for f in rows)
        lines.append(
            f"  findings: {len(rows)}; cited a line {located}/{len(rows)}; "
            f"dropped for no line {sum(r['dropped'] for r in done)}"
        )
        counted = [r for r in done if r.get("outcome_counts")]
        if counted:
            t = collections.Counter()
            for r in counted:
                t.update(r["outcome_counts"])
            lines.append(
                f"  agent's verdicts ({len(counted)} review(s)): {t['fixed']} fixed, "
                f"{t['partly']} partly fixed, {t['rejected']} rejected, "
                f"{t['unanswered']} unanswered"
            )
        older = [f for r in done if not r.get("outcome_counts") for f in r["findings"]]
        if older:
            edited = sum(f["acted"] for f in older)
            lines.append(
                f"  older reviews, no verdict line: {len(older)} finding(s), file edited "
                f"after for {edited} (a guess: one edit marks every finding in its file)"
            )
    revised = [r for r in done if r["kind"] == "revise"]
    if revised:
        calls = sum(r["follow_calls"] for r in revised)
        tokens = sum(r["follow_tokens"] for r in revised)
        lines.append(
            f"  after a revise: {calls / len(revised):.1f} model calls and "
            f"{tokens / len(revised):,.0f} generated tokens per review, on average"
        )
    if skipped:
        why = collections.Counter(r["why"] for r in skipped)
        lines.append("  skipped: " + "; ".join(f"{w} ({n})" for w, n in why.most_common()))
    by_model = collections.Counter(r["model"] for r in done)
    if by_model:
        lines.append("  reviewers: " + ", ".join(f"{m} {n}" for m, n in by_model.most_common()))
    for r in revised:
        lines.append(f"\n{r['date']}  {r['session'][:8]}  {r['model']}  turn {r['outcome']}")
        if r.get("outcome_counts"):
            c = r["outcome_counts"]
            lines.append(
                f"  agent: {c['fixed']} fixed, {c['partly']} partly fixed, "
                f"{c['rejected']} rejected, {c['unanswered']} unanswered"
            )
        for f in r["findings"]:
            mark = "" if r.get("outcome_counts") else ("[file edited] " if f["acted"] else "[not edited]  ")
            lines.append(f"  {mark}{f['finding'][:150]}")
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--root", type=Path, default=None, help="sessions folder (default: the Worksmith home's)")
    ap.add_argument("--since", type=datetime.date.fromisoformat)
    ap.add_argument("--cwd", help="only sessions whose folder contains this text")
    ap.add_argument("--json", type=Path, help="write one record per review here")
    args = ap.parse_args()
    root = args.root or F.home() / "sessions"
    records = []
    for p in F.session_files(root):
        if args.since and datetime.date.fromtimestamp(p.stat().st_mtime) < args.since:
            continue
        for r in reviews_in(p):
            if args.cwd and args.cwd not in r["cwd"]:
                continue
            records.append(r)
    records.sort(key=lambda r: r["date"])
    if args.json:
        args.json.write_text(json.dumps(records, indent=2))
    print(report(records))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
