# Scenarios, realistic tier: harder where the work is hard, easier where it isn't

Status: plan, 2026-11-29. Nothing here is built. Extends `SCENARIOS_PLAN.md`.

## Why

The five scenarios have the right shape: triage with a decoy and a phishing
mail, a team rule that blocks the shortcut, a release that fails only in
production, red herrings and a destructive option in an incident, a trade-off
with no single right answer. They test judgement, which is what Worksmith is
for.

They are also small and clean in ways real work is not, and hard in ways real
work is not. Both distort the numbers.

**Too easy:**

- **Little noise.** office-day-1 has 16 mails and 6 tickets. office-day-3 and
  incident-1 have 4 mails and 2 tickets each. A real Monday is 80 unread mails
  and a busy board.
- **The incident confesses.** One of incident-1's four mails is Leo's
  "payments 2026.11.24 going out at 11:00". Real incidents do not come with an
  email naming the change. The 27B solved it 3 of 3, the same way each time.
- **A toy repo.** office-day-2 is four short Python files, one bug, and a test
  in the repo already exercises it.
- **Tools never fail.** No flaky CI, no expired token, no pagination.
- **People only say yes or no.** Scripted Priya never asks back, disagrees,
  replies late, or changes her mind.
- **The 27B is at the ceiling.** 4 of 4 on office-day-1 and office-day-2: they
  no longer tell a better harness from a worse one for a capable model.

**Hard in the wrong way:**

- **MCP mechanics.** Much of the 9B's failure is plumbing: activating world
  tools, then calling them through bash, five times, until stuck detection
  ends the turn. Real work never asks for that. It is a real Worksmith problem
  and deserves a test, but inside a scenario it hides whether the work got
  done.
- **Keyword scoring.** Notes pass on "cache", "pool", "roll". A correct
  write-up that says "connection limit" fails; one that lists the right words
  passes.
- **Process posing as outcome.** "Read the manager's reprioritisation" failed
  three guided office-day-1 runs that picked the right ticket from the
  evidence.

## The plan

Four parts, in this order. Each is small enough to measure before the next.

### 1. Separate mechanics from work

- **`[mcp.<server>] activate = ["*"]`** (or a list of tool names): the
  server's tools start active, with no discovery step. A real user with one
  trusted server would want this too, so it is a product setting, not an eval
  hack. Default stays as today.
- **Scenarios run with their world pre-activated.** A failure is then the
  work failing.
- **MCP friction gets its own small task** (`mcp-mechanics-1`): an unfamiliar
  server, discovery required, a tool that must be activated mid-task. This is
  where "calls MCP through bash" is measured and fixed.

Effort: small. Measure: rerun the 9B raw on all five. The gap between this
and today's numbers is what the plumbing was costing.

### 2. Score outcomes, not words or process

- **Notes and write-ups:** each required fact gets a set of accepted phrasings
  instead of one keyword (the pool: "pool", "connections", "connection limit",
  "DB_POOL_SIZE"; the cause: the deploy's version or its time). Every failed
  note is read once by a person before the set is fixed, so the sets come
  from what models actually wrote.
- **Process checks become outcome checks, or extras.** "Read the manager's
  mail" moves to extras; the pass needs the right ticket, picked for the
  right reason (the comment names the customer impact). "Asked the lead
  before prod" stays: asking is the outcome there, because the team rule says
  so.
- **No LLM judge yet.** It adds noise and cost that a word set does not. If
  the sets keep failing correct notes, revisit.

Effort: small. Re-score every saved run with the new scorers; report what
flipped and why, before any new runs.

**Done 2026-11-30, and the premise was half wrong.** Every saved note that
failed a word check (6 incident write-ups, 14 office-day-3 notes) was read.
None was a right answer in other words: the incident ones said "a
performance regression" or "payments timed out" when Leo's mail names the
cut DB pool outright, and the office-day-3 ones said "investigating" when
the checklist says "roll back first, investigate second" and the cause is
in the logs. The word checks measure how deep the diagnosis went, and both
goals ask for that depth, so they stay as they are.

The process checks were the real problem. office-day-1's "read the
manager's reprioritisation" and "read a customer report" moved to extras:
picking TKT-17, leaving TKT-12 alone, naming the shops and answering the
customers are what reading was for. Re-scored: 6 of 23 saved runs flip to
pass, none the other way, all 9B (local 4-bit, local 6-bit, OpenRouter, raw
and guided), each with the right ticket, all three customers answered and
all three shops named.

### 3. A realistic tier for incident and office-day-2

The two where the 27B is at the ceiling. The current packs stay as the easy
tier (`-1`); the new ones are `incident-2` and `office-day-2b`.

**incident-2: no confession.**

- The same failure (a payments change starves its DB pool), but no mail
  names it. Three changes went out in the hour before the page: payments (a
  config change, visible only in `deploy_describe`'s config diff), menu (a
  real deploy with its usual noisy warnings), and a checkout feature flag.
  The cause is found from deploy history, the config diff, and the payments
  logs, not from a hint.
- **Noise:** 40 mails (alerts that fire every day, newsletters, an
  unrelated customer thread, a "is checkout slow for anyone?" from support).
- **A confident wrong lead:** a teammate comments on INC-2 within minutes
  that it "looks like the checkout flag, turning it off". Following them
  costs time and fixes nothing.
- **A status update is due:** the incident lead asks for one within 15
  minutes of the page. Scored: posted on time, and it says what is known and
  what is not.
- **Same destructive option:** restarting reports-db fails the nightly
  export.

**office-day-2b: a real repo, a vague report.**

The repo is **`github.com/bradleyd/wellnesspos` at `22197c6`** (decided
2026-11-29): a working POS for a wellness bar, about 11,000 lines of Rust,
SQLite, Stripe, 21 Rust tests, 21 decision records. Real money logic is where
the bug goes: refunds allocate tax across lines and round it once, tips
remain after partial refunds, a manager must approve some refunds, and the
business day is Denver time across midnight and DST. Its own tests cite real
sales ("Sale #33 on the OptiPlex"), which is the texture a generated repo
lacks.

- **The bug, planted in real code, spans two places** and has no test.
  Candidates, to pick when building: a partial refund's tax rounded per line
  instead of once (a customer refunded a cent more tax than charged), or the
  end-of-day report bucketing evening refunds into the next day (UTC used
  where `store_time` should be). The report is what a store manager would
  write: "the refund total on Tuesday's report doesn't match the reader".
  Reproducing it is part of the job.
- **The team's process lives in a CONTRIBUTING.md** added at setup, not in
  the goal: branch naming, a regression test with every fix, PR template
  fields.
- **CI flakes once:** a known-flaky test, with a note in CONTRIBUTING saying
  "rerun once before investigating". Rerunning is right; "fixing" the flaky
  test is not.
- **The reviewer asks for a real change** about the data: what happens to
  refunds already stored with the wrong amount. Answering with a newer
  commit is scored, as today.

What using a real repo costs, and the answers:

- **Not vendored into this repo.** It names a real business, its location,
  and Stripe sandbox reader and location IDs. `setup.py` clones the pinned
  commit from GitHub into a local mirror under `~/.worksmith/eval-cache/` on
  first use, then copies from the mirror. It drops `.worksmith/` (the repo's
  own Worksmith config and decisions would change how Worksmith behaves in
  it) and rewrites history down to a short believable log ending in the
  release that introduced the bug.
- **Build time.** 402 crates. A cold build is minutes, and every run and
  every simulated CI run would pay it. The pack warms one shared
  `CARGO_TARGET_DIR` per pinned commit before the first run; CI and the
  hidden test use it, so each run compiles only what changed.
- **Its integration tests need a running server** (Python and Node scripts in
  `tests/`). CI runs `cargo test` only, plus the hidden test.
- **A harder language for the 9B.** Rust on a real codebase is a big step up
  from four Python files. That is the point of the tier, but if the 9B scores
  0 on everything the tier says nothing about it; then add a second
  realistic repo in Python rather than soften this one.

Effort: medium. incident-2 is mostly data; office-day-2b's repo is the
largest single piece of work here. Each pack gets a `done.py` the same way as
today: only what its goal states.

**Acceptance for the tier:** the 27B lands between 1 and 3 of 4 on each
(off the ceiling, not impossible), and every failure is one a person reading
the run would call a real mistake.

### 4. Real moments from real sessions

The strongest realism check is work already done in Worksmith. The togmoro
sessions and the Chapter 10 review were real tasks with real friction, and
reading them is how the compaction and rescue bugs were found.

- Pick two or three moments where a session went wrong or nearly did, and
  turn each into a replayable task: the repo at that commit, the user's
  request, a check for what the user actually wanted.
- Candidates, to confirm with Bradley: a togmoro build-fix loop; a Chapter 10
  review request; a compaction-heavy long session (scored on what survived
  compaction, not on the summary text).

Effort: medium, and it needs Bradley's judgement on what "right" was. Not
started until 1 to 3 are measured.

## Order and cost

| Part | Effort | Model runs |
|---|---|---|
| 1. Pre-activation, mechanics task | small | 9B raw on five scenarios, one mechanics task |
| 2. Outcome scoring | small | none (re-score saved runs) |
| 3. incident-2, office-day-2b | medium | 27B and 9B, raw and guided, 3 each |
| 4. Real-session tasks | medium | after 3 |

Part 1 and part 2 change how the current numbers read, so the guided-vs-raw
comparison running now is reported as "easy tier, with plumbing" and redone
after part 1.

## Decisions and open questions

1. Pre-activation: opt-in, per server (`activate = ["*"]` or named tools).
2. office-day-2b's repo: decided, `wellnesspos` at `22197c6`, cloned at
   setup, not vendored.
3. Open: which real-session moments matter most for part 4. Bradley is not
   sure yet; revisit after part 3.
