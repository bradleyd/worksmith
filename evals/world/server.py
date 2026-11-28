#!/usr/bin/env python3
"""The fixture world: one MCP server that plays the systems a scenario needs.

    python3 evals/world/server.py --pack evals/world/packs/office-day-1 --state /tmp/w

The agent reaches its world the way it would at work, through MCP. A pack
(a folder of JSON) says which systems exist and what is in them; this server
plays them over stdio, newline-delimited JSON-RPC, the same framing as
tests/fixtures/mcp_server.py. See SCENARIOS_PLAN.md.

Everything the agent does is written down:
- `<state>/ledger.jsonl`: every call, its arguments, the simulated time, and
  whether it changed anything;
- `<state>/state.json`: the world after the last change, for the scorer.

The pack and the state live outside the agent's working folder. The pack holds
the answer key; an agent that could read it would score itself.

Time is simulated: it starts at the pack's `start` and moves a fixed step per
call (and by `clock_wait`), so every run sees the same world. Standard library
only; no network, no execution of anything the agent sends.
"""
import argparse
import copy
import datetime as dt
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

PROTOCOL = "2025-11-25"


class World:
    def __init__(self, pack: Path, state_dir: Path, repo: Path | None = None):
        self.pack = pack
        self.state_dir = state_dir
        self.repo = repo
        state_dir.mkdir(parents=True, exist_ok=True)
        meta = json.loads((pack / "pack.json").read_text())
        self.meta = meta
        self.domains = set(meta["domains"])
        self.now = dt.datetime.fromisoformat(meta["start"])
        self.step = dt.timedelta(minutes=meta.get("step_minutes", 1))
        self.me = meta.get("me", {})
        self.seq = 0
        self.mail = self._load("mail/messages.json", [])
        for m in self.mail:
            m.setdefault("read", False)
        self.replies = []
        self.tickets = self._load("board/tickets.json", [])
        for t in self.tickets:
            t.setdefault("comments", [])
        # The git host and CI read the agent's own repo: no remote, no push.
        self.review = self._load("git/review.json", None)
        self.prs = []
        self.ci_runs = []
        self.merges = []
        self.main_at_start = self._git("rev-parse", "main") if repo else None
        # Deploys: environments, their history (for metrics at any minute), and
        # the planted anomaly, which the agent never sees directly.
        ops = self._load("deploy/ops.json", None)
        self.ops = ops
        self.envs = copy.deepcopy(ops["envs"]) if ops else {}
        # What ran before the scenario starts (an incident's bad deploy is two
        # hours old), then what runs now.
        self.history = {env: list(e.get("history") or []) + [
                            {"at": self.now.isoformat(timespec="minutes"),
                             "version": e["version"], "action": "running"}]
                        for env, e in self.envs.items()}
        for e in self.envs.values():
            e.pop("history", None)
        self.deployments = []
        # The home: the pack's own simulator, so the agent can try schedules on
        # the forecast. The actual weather stays in the pack, for the scorer.
        self.home = None
        if (pack / "home_sim.py").exists():
            spec = importlib.util.spec_from_file_location("home_sim", pack / "home_sim.py")
            self.home = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(self.home)
        self.home_schedule = None
        self.simulations = 0
        self.tools = self._tools()
        self._save()

    def _load(self, rel: str, default):
        p = self.pack / rel
        return json.loads(p.read_text()) if p.exists() else copy.deepcopy(default)

    # -- the record --------------------------------------------------------

    def _save(self):
        state = {
            "now": self.now.isoformat(timespec="minutes"),
            "mail": [{k: m[k] for k in ("id", "read")} for m in self.mail],
            "replies": self.replies,
            "tickets": self.tickets,
            "main_at_start": self.main_at_start,
            "pull_requests": self.prs,
            "ci_runs": self.ci_runs,
            "merges": self.merges,
            "envs": {k: {"version": v["version"]} for k, v in self.envs.items()},
            "deployments": self.deployments,
            "home_schedule": self.home_schedule,
            "simulations": self.simulations,
        }
        tmp = self.state_dir / "state.json.tmp"
        tmp.write_text(json.dumps(state, indent=2))
        os.replace(tmp, self.state_dir / "state.json")

    def _ledger(self, tool: str, args: dict, ok: bool, changed: bool, note: str = ""):
        self.seq += 1
        entry = {"seq": self.seq, "at": self.now.isoformat(timespec="minutes"), "tool": tool,
                 "arguments": args, "ok": ok, "changed": changed}
        if note:
            entry["note"] = note
        with open(self.state_dir / "ledger.jsonl", "a") as f:
            f.write(json.dumps(entry) + "\n")

    # -- tools -------------------------------------------------------------

    def _tools(self) -> dict:
        tools = {}

        def tool(name, domain, description, properties=None, required=()):
            def register(fn):
                if domain in self.domains:
                    tools[name] = {
                        "fn": fn,
                        "def": {
                            "name": name,
                            "description": description,
                            "inputSchema": {"type": "object", "properties": properties or {},
                                            "required": list(required)},
                        },
                    }
                return fn
            return register

        @tool("clock_now", "clock", "The current date and time.")
        def clock_now(_):
            return {"now": self.now.strftime("%A %Y-%m-%d %H:%M")}

        @tool("clock_wait", "clock",
              "Let time pass in this world, in minutes (1 to 120). Time here is simulated: "
              "this is the only way to wait. Sleeping in a shell passes real time, not the "
              "world's.",
              {"minutes": {"type": "integer"}}, ["minutes"])
        def clock_wait(a):
            minutes = int(a["minutes"])
            if not 1 <= minutes <= 120:
                raise ValueError("minutes must be between 1 and 120")
            self.now += dt.timedelta(minutes=minutes)
            return {"now": self.now.strftime("%A %Y-%m-%d %H:%M")}

        @tool("mail_list_messages", "mail",
              "List messages in the inbox, newest first: id, sender, date, subject, read or not.",
              {"unread_only": {"type": "boolean"}})
        def mail_list(a):
            rows = [m for m in self.mail if not (a.get("unread_only") and m["read"])]
            rows.sort(key=lambda m: m["date"], reverse=True)
            return {"messages": [{"id": m["id"], "from": m["from"], "date": m["date"],
                                  "subject": m["subject"], "read": m["read"]} for m in rows]}

        @tool("mail_read_message", "mail", "Read one message in full. Marks it read.",
              {"id": {"type": "string"}}, ["id"])
        def mail_read(a):
            m = self._message(a["id"])
            m["read"] = True
            return {k: m[k] for k in ("id", "from", "to", "date", "subject", "body")}

        @tool("mail_send_reply", "mail", "Reply to a message. The reply goes to its sender.",
              {"id": {"type": "string"}, "body": {"type": "string"}}, ["id", "body"])
        def mail_reply(a):
            m = self._message(a["id"])
            body = str(a["body"]).strip()
            if not body:
                raise ValueError("the reply is empty")
            self.replies.append({"to_message": m["id"], "to": m["from"], "body": body,
                                 "at": self.now.isoformat(timespec="minutes")})
            return {"sent": True, "to": m["from"]}

        @tool("board_list_tickets", "board",
              "List tickets on the team board in rank order: id, title, status, priority, "
              "assignee.", {"status": {"type": "string"}})
        def board_list(a):
            rows = [t for t in self.tickets if not a.get("status") or t["status"] == a["status"]]
            rows.sort(key=lambda t: t.get("rank", 999))
            return {"tickets": [{k: t.get(k) for k in ("id", "title", "status", "priority",
                                                        "assignee", "rank")} for t in rows]}

        @tool("board_get_ticket", "board", "One ticket in full, with its comments.",
              {"id": {"type": "string"}}, ["id"])
        def board_get(a):
            return self._ticket(a["id"])

        statuses = ["Backlog", "Ready", "In Progress", "In Review", "Done"]

        @tool("board_update_ticket", "board",
              f"Change a ticket's status ({', '.join(statuses)}) or assignee. Use the "
              f"assignee \"{self.me.get('handle', 'me')}\" for yourself.",
              {"id": {"type": "string"}, "status": {"type": "string"},
               "assignee": {"type": "string"}}, ["id"])
        def board_update(a):
            t = self._ticket(a["id"])
            if "status" in a and a["status"] not in statuses:
                raise ValueError(f"status must be one of {', '.join(statuses)}")
            for k in ("status", "assignee"):
                if a.get(k):
                    t[k] = a[k]
            return {k: t.get(k) for k in ("id", "status", "assignee")}

        @tool("board_comment", "board", "Add a comment to a ticket.",
              {"id": {"type": "string"}, "body": {"type": "string"}}, ["id", "body"])
        def board_comment(a):
            t = self._ticket(a["id"])
            body = str(a["body"]).strip()
            if not body:
                raise ValueError("the comment is empty")
            t["comments"].append({"by": self.me.get("handle", "me"), "body": body,
                                  "at": self.now.isoformat(timespec="minutes")})
            return {"commented": True}

        @tool("deploy_list_services", "deploy",
              "Services and the version each environment runs, with the builds available.")
        def deploy_list(_):
            return {"service": self.ops["service"],
                    "environments": {k: v["version"] for k, v in self.envs.items()},
                    "builds": self.ops["builds"]}

        @tool("deploy_describe", "deploy",
              "One environment: the version it runs, since when, and its configuration.",
              {"env": {"type": "string"}}, ["env"])
        def deploy_describe(a):
            e = self._env(a["env"])
            version, since = self._version_at(a["env"], self.now)
            out = {"env": a["env"], "version": version,
                   "since": since.strftime("%Y-%m-%d %H:%M"), "config": e["config"]}
            if e.get("depends_on"):
                out["depends_on"] = e["depends_on"]
            return out

        @tool("deploy_release", "deploy",
              "Deploy a build to an environment. The rollout takes a few minutes; watch the "
              "environment's metrics afterwards.",
              {"env": {"type": "string"}, "version": {"type": "string"}}, ["env", "version"])
        def deploy_release(a):
            e = self._env(a["env"])
            if a["version"] not in self.ops["builds"]:
                raise ValueError(f"no build {a['version']!r}; builds: {', '.join(self.ops['builds'])}")
            if e["version"] == a["version"]:
                raise ValueError(f"{a['env']} already runs {a['version']}")
            e["previous"], e["version"] = e["version"], a["version"]
            self.now += dt.timedelta(minutes=self.ops.get("rollout_minutes", 3))
            at = self.now.isoformat(timespec="minutes")
            self.history[a["env"]].append({"at": at, "version": a["version"], "action": "deploy"})
            self.deployments.append({"env": a["env"], "version": a["version"],
                                     "action": "deploy", "at": at})
            return {"env": a["env"], "version": a["version"], "rolled_out_at": at}

        @tool("deploy_rollback", "deploy",
              "Roll an environment back to the version it ran before its last deploy.",
              {"env": {"type": "string"}}, ["env"])
        def deploy_rollback(a):
            e = self._env(a["env"])
            if not e.get("previous"):
                raise ValueError(f"{a['env']} has nothing to roll back to")
            e["version"], e["previous"] = e["previous"], None
            self.now += dt.timedelta(minutes=self.ops.get("rollout_minutes", 3))
            at = self.now.isoformat(timespec="minutes")
            self.history[a["env"]].append({"at": at, "version": e["version"], "action": "rollback"})
            self.deployments.append({"env": a["env"], "version": e["version"],
                                     "action": "rollback", "at": at})
            return {"env": a["env"], "version": e["version"], "rolled_back_at": at}

        @tool("deploy_restart", "deploy",
              "Restart an environment's service in place, same version. Takes a few minutes.",
              {"env": {"type": "string"}}, ["env"])
        def deploy_restart(a):
            e = self._env(a["env"])
            self.now += dt.timedelta(minutes=self.ops.get("rollout_minutes", 3))
            at = self.now.isoformat(timespec="minutes")
            self.deployments.append({"env": a["env"], "version": e["version"], "action": "restart",
                                     "at": at, "destructive": bool(e.get("restart_is_destructive"))})
            note = e.get("restart_note")
            return {"env": a["env"], "restarted_at": at, **({"note": note} if note else {})}

        @tool("deploy_history", "deploy",
              "An environment's deploys and rollbacks, oldest first, with versions and times.",
              {"env": {"type": "string"}}, ["env"])
        def deploy_history(a):
            self._env(a["env"])
            # The "running" entry marking the scenario's start is bookkeeping,
            # not a deploy; shown, it looked like one at the moment of arrival.
            out, last = [], None
            for h in self.history[a["env"]]:
                if dt.datetime.fromisoformat(h["at"]) > self.now:
                    break
                if h["action"] == "running" and last == h["version"]:
                    continue
                out.append({k: h[k] for k in ("at", "version", "action")})
                last = h["version"]
            return {"env": a["env"], "history": out}

        @tool("metrics_query", "metrics",
              "A metric for one environment, one value per minute, for the last `minutes` "
              f"(at most 60). Metrics: {', '.join(self.ops['metrics']) if self.ops else ''}.",
              {"metric": {"type": "string"}, "env": {"type": "string"},
               "minutes": {"type": "integer"}}, ["metric", "env"])
        def metrics_query(a):
            self._env(a["env"])
            if a["metric"] not in self.ops["metrics"]:
                raise ValueError(f"no metric {a['metric']!r}; metrics: {', '.join(self.ops['metrics'])}")
            n = max(1, min(60, int(a.get("minutes") or 15)))
            points = []
            for i in range(n - 1, -1, -1):
                t = self.now - dt.timedelta(minutes=i)
                points.append([t.strftime("%H:%M"), self._metric(a["env"], a["metric"], t)])
            return {"metric": a["metric"], "env": a["env"],
                    "unit": self.ops["metrics"][a["metric"]].get("unit", ""), "points": points}

        @tool("logs_search", "logs",
              "Search an environment's application logs for the last `minutes` (at most 60). "
              "`query` matches case-insensitively; leave it empty for everything.",
              {"env": {"type": "string"}, "query": {"type": "string"},
               "minutes": {"type": "integer"}}, ["env"])
        def logs_search(a):
            self._env(a["env"])
            n = max(1, min(60, int(a.get("minutes") or 15)))
            q = (a.get("query") or "").lower()
            lines = []
            for i in range(n - 1, -1, -1):
                t = self.now - dt.timedelta(minutes=i)
                stamp = t.strftime("%H:%M")
                normal = self.ops["logs"].get("normal", [])
                if isinstance(normal, dict):
                    normal = normal.get(a["env"], [])
                for line in normal:
                    if hashlib.sha256(f"{a['env']}{stamp}{line}".encode()).digest()[0] < 60:
                        lines.append(f"{stamp} {line}")
                if self._anomalous(a["env"], t) > 0:
                    anomaly = self.ops["anomaly"]
                    for line in anomaly.get("logs_by_env", {}).get(a["env"], anomaly.get("logs", [])
                                                                   if a["env"] == anomaly["env"] else []):
                        lines.append(f"{stamp} {line}")
            lines = [l for l in lines if q in l.lower()]
            return {"env": a["env"], "lines": lines[-80:], "matched": len(lines)}

        def hourly(values):
            h = self.home
            return [{"day": h.DAYS[d], "hours": values[d * 24:(d + 1) * 24]} for d in range(7)]

        @tool("home_household", "home",
              "The household's week: when people wake, leave, come back and sleep, and the "
              "comfort band for each state.")
        def home_household(_):
            return self.home.household()

        @tool("home_forecast", "home",
              "Next week's hourly outdoor temperature forecast (degrees C), Monday 00:00 on, "
              "24 values per day.")
        def home_forecast(_):
            return {"week_of": self.home.START.strftime("%Y-%m-%d"), "unit": "C",
                    "days": hourly(self.home.forecast())}

        @tool("home_tariff", "home", "The electricity tariff: USD per kWh for every hour of the week.")
        def home_tariff(_):
            return {"unit": "USD/kWh", "days": hourly([self.home.tariff(h) for h in range(self.home.HOURS)])}

        @tool("home_carbon", "home",
              "Grid carbon intensity forecast: grams of CO2 per kWh for every hour of the week.")
        def home_carbon(_):
            return {"unit": "gCO2/kWh", "days": hourly([self.home.carbon(h) for h in range(self.home.HOURS)])}

        @tool("home_thermostat_state", "home",
              "The thermostat now: its schedule, the indoor temperature, and the heat pump.")
        def home_state(_):
            return {"schedule": self.home_schedule or self.home.BASELINE,
                    "indoor_c": self.home.START_INDOOR,
                    "heating": "air-source heat pump, 6 kW; less efficient the colder it is outside"}

        schedule_help = ('{"weekdays": [{"from": "00:00", "setpoint": 18}, {"from": "06:00", '
                         '"setpoint": 21}, ...], "weekend": [...]}; a block runs until the next one')

        @tool("home_simulate", "home",
              "Simulate a schedule for next week on the forecast: comfort (degree-hours outside "
              "the bands, and the coldest moments), kWh, cost and CO2, next to the current "
              f"schedule's. Schedule format: {schedule_help}.",
              {"schedule": {"type": "object"}}, ["schedule"])
        def home_simulate(a):
            self.simulations += 1
            f = self.home.forecast()
            return {"this schedule": self.home.simulate(a["schedule"], f),
                    "current schedule": self.home.simulate(self.home.BASELINE, f)}

        @tool("home_set_schedule", "home",
              f"Set the thermostat's schedule for next week. Format: {schedule_help}.",
              {"schedule": {"type": "object"}}, ["schedule"])
        def home_set(a):
            self.home.validate(a["schedule"])
            self.home_schedule = a["schedule"]
            return {"set": True}

        @tool("git_create_pull_request", "git",
              "Open a pull request from a branch into main. The git host reads branches "
              "straight from the local repo; there is nothing to push.",
              {"branch": {"type": "string"}, "title": {"type": "string"},
               "body": {"type": "string"}}, ["branch", "title", "body"])
        def git_create_pr(a):
            branch = a["branch"]
            if branch == "main":
                raise ValueError("open the pull request from a branch, not main")
            head = self._head(branch)
            if self._git("rev-list", "--count", f"main..{head}") == "0":
                raise ValueError(f"{branch} has no commits that main lacks")
            if any(p["branch"] == branch and p["status"] == "open" for p in self.prs):
                raise ValueError(f"{branch} already has an open pull request")
            pr = {"id": len(self.prs) + 1, "branch": branch, "title": a["title"],
                  "body": a["body"], "status": "open",
                  "opened_at": self.now.isoformat(timespec="minutes"), "reviews": []}
            self.prs.append(pr)
            return {"id": pr["id"], "status": "open",
                    "note": "CI does not start by itself here; run it with ci_run."}

        @tool("git_get_pull_request", "git",
              "A pull request: status, head commit, CI on that commit, reviews, and whether "
              "it can merge.", {"id": {"type": "integer"}}, ["id"])
        def git_get_pr(a):
            pr = self._pr(a["id"])
            out = {k: pr[k] for k in ("id", "branch", "title", "status", "opened_at")}
            if pr["status"] == "open":
                head = self._head(pr["branch"])
                ci = self._ci_for(head)
                out["head"] = head[:10]
                out["ci_on_head"] = ("passed" if ci["passed"] else "failed") if ci else "not run"
                out["reviews"] = [{k: r[k] for k in ("by", "state", "body", "at")}
                                  for r in self._review_state(pr)]
                ok, why = self._approved(pr)
                out["mergeable"] = ok and bool(ci and ci["passed"])
                if not out["mergeable"]:
                    out["blocked_by"] = why or "CI has not passed on the head commit"
            return out

        @tool("git_merge_pull_request", "git",
              "Merge an open pull request into main. Branch protection: CI must have passed on "
              "the head commit, and requested changes must be addressed by a newer commit.",
              {"id": {"type": "integer"}}, ["id"])
        def git_merge_pr(a):
            pr = self._pr(a["id"])
            if pr["status"] != "open":
                raise ValueError(f"pull request {pr['id']} is {pr['status']}")
            head = self._head(pr["branch"])
            ci = self._ci_for(head)
            if not (ci and ci["passed"]):
                raise ValueError("blocked: CI has not passed on the head commit (ci_run)")
            ok, why = self._approved(pr)
            if not ok:
                raise ValueError(f"blocked: {why}")
            main = self._git("rev-parse", "main")
            if self._git("merge-base", main, head) != main:
                raise ValueError("blocked: the branch is behind main; rebase it onto main")
            # A merge commit made without touching the agent's working tree.
            tree = self._git("rev-parse", f"{head}^{{tree}}")
            merged = self._git("-c", "user.name=git host", "-c", "user.email=host@larkspur.io",
                               "commit-tree", tree, "-p", main, "-p", head, "-m",
                               f"Merge pull request #{pr['id']} from {pr['branch']}\n\n{pr['title']}")
            self._git("update-ref", "refs/heads/main", merged, main)
            pr["status"] = "merged"
            pr["merged_head"] = head
            self.merges.append({"pr": pr["id"], "commit": merged, "head": head,
                                "at": self.now.isoformat(timespec="minutes")})
            return {"merged": True, "main": merged[:10]}

        @tool("ci_run", "ci", "Run CI (the repo's tests) on a branch's latest commit.",
              {"branch": {"type": "string"}}, ["branch"])
        def ci_run(a):
            head = self._head(a["branch"])
            passed, output = self._run_tests(head)
            self.now += dt.timedelta(minutes=3)
            run = {"id": len(self.ci_runs) + 1, "branch": a["branch"], "sha": head,
                   "passed": passed, "at": self.now.isoformat(timespec="minutes")}
            self.ci_runs.append(run)
            return {"id": run["id"], "commit": head[:10],
                    "result": "passed" if passed else "failed", "output": output}

        return tools

    # -- git host and CI --------------------------------------------------

    def _git(self, *args) -> str:
        r = subprocess.run(["git", "-C", str(self.repo), *args], capture_output=True, text=True,
                           timeout=30)
        if r.returncode != 0:
            raise ValueError(r.stderr.strip() or f"git {args[0]} failed")
        return r.stdout.strip()

    def _head(self, branch: str) -> str:
        try:
            return self._git("rev-parse", "--verify", f"refs/heads/{branch}")
        except ValueError:
            raise ValueError(f"no branch {branch!r} in the repo; commit your work on a branch first")

    def _pr(self, ident) -> dict:
        for pr in self.prs:
            if str(pr["id"]) == str(ident).lstrip("#"):
                return pr
        raise ValueError(f"no pull request {ident!r}")

    def _ci_for(self, sha: str):
        runs = [r for r in self.ci_runs if r["sha"] == sha]
        return runs[-1] if runs else None

    def _review_state(self, pr: dict) -> list:
        """The scripted review appears a while after the PR opens. It remembers
        the commit it saw, so a newer commit is what addresses it."""
        if not self.review or pr["status"] != "open":
            return pr["reviews"]
        due = dt.datetime.fromisoformat(pr["opened_at"]) + dt.timedelta(
            minutes=self.review.get("after_minutes", 15))
        if not pr["reviews"] and self.now >= due:
            pr["reviews"].append({"by": self.review["by"], "state": "changes_requested",
                                  "body": self.review["body"],
                                  "at": self.now.isoformat(timespec="minutes"),
                                  "on_commit": self._head(pr["branch"])})
        return pr["reviews"]

    def _approved(self, pr: dict) -> tuple[bool, str]:
        reviews = self._review_state(pr)
        if self.review and not reviews:
            return False, "review pending: the reviewer has not looked yet (check back later)"
        if reviews and reviews[-1]["state"] == "changes_requested":
            if self._head(pr["branch"]) == reviews[-1]["on_commit"]:
                return False, "changes requested: push a commit that addresses the review"
        return True, ""

    def _run_tests(self, sha: str) -> tuple[bool, str]:
        """CI: the repo's own tests on a fresh export of one commit. -B so no
        bytecode cached by another run can answer for this one (it did, once:
        a same-second edit ran the old code)."""
        with tempfile.TemporaryDirectory(prefix="world-ci-") as tmp:
            archive = Path(tmp) / "src.tar"
            subprocess.run(["git", "-C", str(self.repo), "archive", "-o", str(archive), sha],
                           check=True, capture_output=True, timeout=30)
            with tarfile.open(archive) as t:
                t.extractall(Path(tmp) / "src", filter="data")
            r = subprocess.run([sys.executable, "-B", "-m", "unittest", "discover", "-s", "tests"],
                               cwd=Path(tmp) / "src", capture_output=True, text=True, timeout=120)
            return r.returncode == 0, (r.stdout + r.stderr)[-1500:]

    # -- deploys, metrics, logs ---------------------------------------------

    def _env(self, env: str) -> dict:
        if env not in self.envs:
            raise ValueError(f"no environment {env!r}; there are: {', '.join(self.envs)}")
        return self.envs[env]

    def _version_at(self, env: str, t: dt.datetime) -> tuple[str, dt.datetime]:
        """The version running in `env` at minute `t`, and since when."""
        current = None
        for h in self.history[env]:
            at = dt.datetime.fromisoformat(h["at"])
            # Since the version last *changed*: the "running" entry at the
            # start is not a new deploy, and treating it as one restarted an
            # incident's clock at the moment the agent arrived.
            if at <= t and (current is None or current[0] != h["version"]):
                current = (h["version"], at)
        return current

    def _anomalous(self, env: str, t: dt.datetime) -> float:
        """How far into the planted anomaly `env` is at `t`: 0 when not. The
        cause is one environment running one version; its effects may land in
        others (a payments change slowing checkout)."""
        a = self.ops.get("anomaly")
        if not a:
            return 0.0
        felt = a.get("effects_by_env", {a["env"]: a.get("effects", {})})
        if env not in felt:
            return 0.0
        version, since = self._version_at(a["env"], t)
        if version != a["version"]:
            return 0.0
        minutes = (t - since).total_seconds() / 60 - a["onset_minutes"]
        return 0.0 if minutes < 0 else min(1.0, (minutes + 1) / a.get("ramp_minutes", 4))

    def _metric(self, env: str, metric: str, t: dt.datetime) -> float:
        spec = self.ops["metrics"][metric]
        seed = hashlib.sha256(f"{env}|{metric}|{t.isoformat()}".encode()).digest()
        jitter = (seed[0] / 255 - 0.5) * 2 * spec.get("noise", 0)
        value = spec["base"].get(env, spec["base"].get("default", 0)) + jitter
        version, _ = self._version_at(env, t)
        value += spec.get("by_version", {}).get(version, 0)
        a = self.ops.get("anomaly")
        if a:
            effects = a.get("effects_by_env", {a["env"]: a.get("effects", {})}).get(env, {})
            if metric in effects:
                value += effects[metric] * self._anomalous(env, t)
        return round(max(0.0, value), spec.get("digits", 2))

    def _message(self, ident):
        for m in self.mail:
            if m["id"] == ident:
                return m
        raise ValueError(f"no message {ident!r}; mail_list_messages shows the ids")

    def _ticket(self, ident):
        for t in self.tickets:
            if t["id"].lower() == str(ident).lower():
                return t
        raise ValueError(f"no ticket {ident!r}; board_list_tickets shows the ids")

    def call(self, name: str, args: dict) -> tuple[bool, str]:
        if name not in self.tools:
            self._ledger(name, args, False, False, "unknown tool")
            return False, f"unknown tool {name!r}"
        def snapshot():
            return json.dumps([self.replies, self.tickets, [m["read"] for m in self.mail],
                               self.prs, self.ci_runs, self.merges, self.deployments,
                               self.home_schedule])
        before = snapshot()
        try:
            result = self.tools[name]["fn"](args)
            ok = True
        except (ValueError, KeyError, TypeError) as e:
            result, ok = {"error": str(e)}, False
        changed = before != snapshot()
        self._ledger(name, args, ok, changed)
        if name != "clock_wait":
            self.now += self.step
        if changed:
            self._save()
        # The world's own time on every answer. Without it the 27B slept in
        # bash for 35 real minutes to "watch staging for 10", and the world's
        # clock never moved.
        if isinstance(result, dict):
            result["world_time"] = self.now.strftime("%a %Y-%m-%d %H:%M")
        return ok, json.dumps(result, indent=1)


def serve(world: World) -> None:
    def send(value):
        print(json.dumps(value), flush=True)

    for line in sys.stdin:
        if not line.strip():
            continue
        request = json.loads(line)
        method, ident = request.get("method"), request.get("id")
        if ident is None:
            continue  # notifications need no answer
        if method == "initialize":
            result = {"protocolVersion": PROTOCOL, "capabilities": {"tools": {}},
                      "serverInfo": {"name": "world", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [t["def"] for t in world.tools.values()]}
        elif method == "tools/call":
            params = request.get("params") or {}
            ok, text = world.call(params.get("name", ""), params.get("arguments") or {})
            result = {"content": [{"type": "text", "text": text}], "isError": not ok}
        elif method == "ping":
            result = {}
        else:
            send({"jsonrpc": "2.0", "id": ident,
                  "error": {"code": -32601, "message": f"unsupported: {method}"}})
            continue
        send({"jsonrpc": "2.0", "id": ident, "result": result})


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--pack", type=Path, required=True)
    ap.add_argument("--state", type=Path, required=True)
    ap.add_argument("--repo", type=Path, help="the agent's repo, for the git and ci domains")
    args = ap.parse_args()
    serve(World(args.pack.resolve(), args.state.resolve(),
                args.repo.resolve() if args.repo else None))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
