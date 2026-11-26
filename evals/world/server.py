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
import json
import os
import sys
from pathlib import Path

PROTOCOL = "2025-11-25"


class World:
    def __init__(self, pack: Path, state_dir: Path):
        self.pack = pack
        self.state_dir = state_dir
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

        @tool("clock_wait", "clock", "Let time pass, in minutes (1 to 120).",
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

        return tools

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
        before = json.dumps([self.replies, self.tickets, [m["read"] for m in self.mail]])
        try:
            result = self.tools[name]["fn"](args)
            ok = True
        except (ValueError, KeyError, TypeError) as e:
            result, ok = {"error": str(e)}, False
        changed = before != json.dumps([self.replies, self.tickets, [m["read"] for m in self.mail]])
        self._ledger(name, args, ok, changed)
        if name != "clock_wait":
            self.now += self.step
        if changed:
            self._save()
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
    args = ap.parse_args()
    serve(World(args.pack.resolve(), args.state.resolve()))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
