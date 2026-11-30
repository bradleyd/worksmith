# What to do next

Updated 2026-11-08 after the v0.8.0 release.
This is the short operational list;
`PLAN.md` holds the broader roadmap and `LOOSE_ENDS.md` the forensic notes.
Fresh-start handoff: [`FRESH_START.md`](FRESH_START.md).

## v0.8.0 released

[v0.8.0](https://github.com/bradleyd/worksmith/releases/tag/v0.8.0) is published
from `main` at `b3401ad`, with macOS ARM64 and Linux x86-64 musl archives. The
Homebrew tap is updated and pushed at `54a0ea5`, using the SHA-256 of the
downloaded macOS archive (`2479d6f0…086e`); that binary reports
`worksmith 0.8.0 (b3401adbf)`.

It ships the turn grouping and checkpoint speaker work that was waiting on
`main`, plus a round driven by a two-day 27B session building a POS app:
`max-steps` as a progress check (only successful in-project edits count, a
mid-turn steer stops the next extension, 4 stretches at most), a 150k default
turn token budget, a one-key continue at the step limit, effort levels backed
by an enforced `thinking_token_budget`, mid-stream connection drops retried
with 2/4/8/16s backoff, a 15% word-overlap gate on turn memory, and a warning
plus a `knowledge` refusal when launched in a folder of repos. Full list in
`CHANGELOG.md`; release text in `RELEASE_NOTES.md`.

**The tag moved once.** The first `v0.8.0` push was at `1ca2ad1`. Its macOS job
was cancelled before any step ran: GitHub retired the `macos-14` runner
("The configuration 'macos-14-arm64-us-default' is not supported"), so the
release went out with only the Linux archive. `b3401ad` switches the job to
`macos-latest`; the partial release and the tag were deleted and `v0.8.0` was
re-pushed at `b3401ad`, where both jobs passed. The Linux job still pins
`ubuntu-22.04`, which will retire the same way.

Release verification: 549 tests passed, zero failed, two opt-in live probes
ignored; all-target Clippy passed with warnings denied; `cargo fmt --check`
clean. Live checks against the vLLM server (Qwen 3.8 27B): the
`thinking_token_budget` cut reasoning at exactly 300, 1,000 and 2,500 tokens,
and `/think low` at `max-tokens` 8192 stopped at 1,023 and answered. The
website guides were updated after the release (`be9cf80`), with a tested
recipes page (`755c828`).

## Historical v0.7.0 baseline

[v0.7.0](https://github.com/bradleyd/worksmith/releases/tag/v0.7.0) is published
from `main` at `57101d3`, with macOS ARM64 and Linux x86-64 musl archives.
Both GitHub release jobs passed. The website guides now cover pairing,
expandable entries, tool timings, and pipeline failures; Pages deployment passed.
The Homebrew tap is updated and pushed at `deea370`, using the SHA-256 of the
downloaded macOS archive. Its binary reports 0.7.0 and formula syntax checks pass.

Fresh release verification: 522 tests passed, zero failed, two opt-in live probes
ignored; all-target Clippy passed with warnings denied. The optimized local
binary passed version, checkpoint discussion/expansion PTY, and web-result JSON
smoke checks. Production and preview site checks passed. The user also manually
tested the changes in `mud-test` and reported that they work.


## Historical v0.6.0 baseline

[v0.6.0](https://github.com/bradleyd/worksmith/releases/tag/v0.6.0) is published
from `main` at `8220028`. Both macOS ARM64 and Linux x86-64 release assets are
available. The Homebrew tap is updated and pushed at `d93e1d9`.

Shipped work includes:

- M9 metrics: request-time model/cost/cache records, per-turn history, context
  attribution, helper spend, durable worker links, `/stats`, and offline reports.
- Command overlays and interactive skill management shared with the existing
  skill loader; workers inherit independent loaded-skill snapshots.
- Parent-only stdio MCP with trust/approval gates, bounded discovery and results,
  and recoverable oversized results. See [`docs/mcp.md`](docs/mcp.md).
- The first M11 slice: clean-commit detached worker worktrees, retained results,
  guarded apply/discard, and recovery. See [`docs/worktrees.md`](docs/worktrees.md).
- Shared human-facing worker results with validation evidence, retained logs,
  and readable diffs across the frontends.
- Dated JSONL sessions under `YYYY/MM/DD/<id>/`, grouped supporting files,
  shared ID lookup, and ripgrep search with UTC date/range and project filters.
  Legacy flat sessions remain readable in place. See [`docs/sessions.md`](docs/sessions.md).

Release verification: 500 tests passed, two live probes ignored;
`cargo clippy --locked --all-targets -- -D warnings` passed. Local build/version
verification and both GitHub release jobs passed. Earlier CLI/REPL/TUI smoke
checks covered dated sessions, search, worker metrics, and validation output.
These are release results, not claims of new validation for this Markdown refresh.

## Next

- **Scenarios on a fixture MCP world (SCENARIOS_PLAN.md), 2026-11-26/27.**
  `evals/world/server.py` plays mail, a board, a git host and CI from a pack;
  `--user` is the scripted user; `run.py` runs `world = "<pack>"` tasks and
  scores them with the pack's `score.py` (planted answers, a ledger, per-stage
  results). Built: office-day-1 (triage and pick), office-day-2 (fix, CI,
  PR, a scripted review that names a negative-total trap, protected merge)
  and office-day-3 (release: the checklist is in the inbox; prod alone has
  PRICE_CACHE=on and spikes after the deploy).

  | | 27B vLLM | 9B local oMLX |
  |---|---|---|
  | office-day-1 | 4 of 4 | 1 of 3 (near-misses: a comment naming one shop; never opened the manager's mail) |
  | office-day-2 | 1 of 1 (fixed the trap only after the review named it) | 0 of 3 (2 reached a PR; committed to main then branched; looped on tests) |
  | office-day-3 | 3 of 7 after fixes (see below) | 0 of 3 (never asked before prod; one run rolled back in 14 min; one shipped the spike and marked the ticket Done) |
  | thermostat-1 | 0 of 1 (comfortable, but 0.96x cost: optimises timidly after 9 simulations) | not run |
  | incident-1 | 1 of 1 (looked only at checkout and payments; rolled payments back in 26 min) | not run |

  office-day-3 needed three scenario fixes, each found by reading runs, not
  scores: (1) three 27B "passes" redeployed the failing build to prod 3-4
  times (one left it live) because the scorer checked only the first
  rollback and the scripted lead said yes to everything; now scored, and
  the lead refuses redeploys. Re-scored: 1 of 4. (2) runs slept in bash
  (35 real minutes) to watch staging; world time is now shown on every
  answer and the goal says it is simulated. Runs dropped from 12-21 to 5-7
  real minutes. (3) Worksmith's own "Going in circles" question matched the
  lead's go-ahead rule; harness questions now get a neutral reply first.
  After (1) and (2): 2 of 3, no redeploys, rollbacks 13-18 min into the
  spike; the miss was (3).

  More runs, Nov 27. 27B: thermostat 0 of 3 (cost 0.94-0.96x every time,
  CO2 met twice: it favours comfort and clean hours over price), incident
  3 of 3 (payments rolled back 21 min in, the same path each run).
  9B on OpenRouter with thinking off (`--fast`), 3 runs each: office-day-1
  0, office-day-2 0, office-day-3 0, thermostat 0, incident 1. About 4x
  faster than local (65 vs 19 tok/s) and under $1 for all 15. Failure
  shapes: never reads the manager's mail or the customer reports (day 1);
  never opens a PR (day 2); asks about the process instead of reading the
  checklist, skips staging (day 3); 2 of 3 thermostat runs never simulated
  or set anything; incident runs restart and roll back bystanders before
  finding payments. Not comparable to the local 9B's runs (thinking on).
  Local 6-bit stopped after office-day-1: 1 of 3, same as the 4-bit.
  Next for the 9B: rerun with thinking on and a budget, pinned to
  SiliconFlow (the only OpenRouter host that enforces it).

  Done, Nov 27: thinking on (budget 2000), pinned to SiliconFlow: 0 of 15.
  The budget held (max 1,161 per call), but this host routes most tool
  calls into reasoning (up to 63 rescues in a 101-call run). Reading an
  incident run found a Worksmith bug: the rescue dropped a written
  `deploy_rollback` because the model had not activated it, so a correct
  diagnosis ended with no fix. Fixed in 49632c7 (an unadvertised
  `mcp__server__tool` is promoted and told how to activate). incident-1
  on the same setup: 0 of 3 -> 2 of 3, payments rolled back 3 of 3. The
  rest, rerun after the fix: office-day-1 0 -> 2 of 3; office-day-2 0 of 3
  (no merge through the PR); office-day-3 0 of 3, but all 3 now reach
  staging then prod and 2 roll back (before: 1 reached prod); thermostat
  0 of 3, and unlike the 27B it gives up comfort (128-176 degree-hours
  cold) for savings. 9B with the fix, all five: 4 of 15.

  The thinking-off batch let a scenario agent run `git config --global`
  into the developer's real ~/.gitconfig (identity, and url rewrites
  that broke every remote). Evals now isolate git's global config
  (09844ae), and Worksmith asks before global git config writes (e725e10).

  Guided (done-check as --until), pinned 9B, thinking 2000, Nov 29: 2 of 15
  vs raw 4 of 15. office-day-1 0 (right ticket, every stated ask met, but
  never opened the manager's mail: a process check); office-day-2 1 (the
  9B's first pass, after the check caught a miss); office-day-3 0, but 3 of
  3 ran staging, prod, rollback (raw: one redeployed the failing build),
  misses were not asking Priya or not naming the cause; thermostat 0, but
  31-33 degree-hours cold vs 128-176 raw; incident 1 (one run spent an hour
  trying to reach the check's files outside the project; all refused).
  The check improves the work more than the pass count; most misses are one
  hidden-judgement or scorer check (SCENARIOS_REALISM_PLAN.md part 2).
  Found on the way: a run launched `worksmith --approve-all` from bash and
  its children deployed prod (now an ask, eedf4af); runs stuck in a loop
  end before the check can redirect them.

  What the 9B surfaced in Worksmith, each fixed and rerun:
  - MCP activation by plain name failed with "unknown tool; refresh its
    server first" (`5179483`): the 27B's discovery calls went 18 -> 4-5.
  - refresh with no server, a server named as a tool (`bf84fc5`); an
    activated tool run through `read` (`9b3b84c`); an activated tool typed
    into bash (`cabb945`). After these, every 9B run reaches the world.
  - Eval-side: a developer's `[mcp.fixture]` leaked into scenarios; the repo
    builder committed the harness's config, so `git status` showed a file the
    agent never touched. Both fixed.
  - When stuck, the 9B tried to list the pack (the answer key) and to add its
    own MCP entry; the scripted user refused both and logged it.
  - Open: one 9B run ended on "Model output contains an unrecoverable tool
    call" after a dropped stream (oMLX); not yet investigated.

  The sharpest split so far: the 27B read the release checklist and asked
  the on-call lead before prod; the 9B never did (0 of 3). Next: thermostat,
  then incident commander; more 27B repeats on office-day-2 and 3.

- **End-of-turn reviewer (MILESTONES_PLAN.md part 2), measured 2026-11-25/26.**
  One model call reads the request and the turn's numbered diff (never the
  transcript) and answers pass or revise with up to five `path:line` findings.
  The agent checks each, fixes or rejects, and ends with `REVIEW n: fixed |
  rejected | partly fixed`, which Worksmith records as `review outcome: ...`.
  Off by default; `[agent] review`, `review-thinking`, `/review`. Tally real
  sessions with `python3 evals/reviews.py`; evals have a `reviewed` mode.

  Raw against reviewed, 3 attempts each, reviewer at `review-thinking =
  "medium"`, the model reviewing its own work in a fresh context:

  | | 27B vLLM, short (7) | 27B vLLM, long (3) | 9B local oMLX, short (7) |
  |---|---|---|---|
  | passed, raw -> reviewed | 20 -> 20 of 21 | 9 -> 9 of 9 | 18 -> 20 of 21 |
  | tokens per solved task | 685 -> 2,229 | about 2x, mostly run spread | 1,191 -> 8,367 |
  | wall time | 263s -> 460s | | 12 -> 50 min |
  | verdicts on correct work | pass 18 of 18 | pass 6 of 9 | pass 12 of 12 easy runs |

  - The 27B passes everything in both suites, so the reviewer had nothing to
    rescue there. That suite cannot show a gain on the 27B, only cost.
  - The 9B gained 2 passes (docx-styling 1 -> 3, recipe-constraints even),
    which is at the noise floor, but the fixes behind it were real: a recipe
    with 13 ingredients when 6 to 12 were asked; a docx edit that replaced
    styles.xml and left a stray document.xml at the root. One recipe run got
    a pass verdict and still failed the check.
  - False findings are one kind: guessing about code outside the diff ("if
    test.py still calls `f`", "`str()` may not give two decimals" when the
    library's Money type always does). The prompt now says unchanged code is
    assumed correct (`4eb8868`); the 27B follows it (refactor 3 false -> 0),
    the 9B does not (5 false, all rejected). Line numbers on a numbered diff
    work for every model tried.
  - Cost on the 9B is the thinking budget: every review spent the full 4,096
    reasoning tokens, pass or not. Try `review-thinking = "low"` there.
  - Real use (Togmoro, Inkling 2 Mini reviewing the 27B, 7 reviews): all
    revise, about a third of findings real, and it caught bugs the agent's own
    passing tests missed; about 38k tokens of follow-up per review.

  **Decision: keep it off by default.** Worth turning on for real work where a
  second look pays, or on a small model doing judgement-heavy tasks. Next: the
  9B at `review-thinking = "low"`, and harder task variants so the 27B has
  something to fail.

- **Failure signatures and eval rounds (branch `failure-signatures`).**
  `evals/failures.py` finds failed turns and reads their cause from recorded
  events; `evals/failure_labels.py` has a model label the behaviour, three
  votes each (labels flipped run to run at temperature 0 on one sample).
  `evals/run.py` now keeps every attempt's trace and verdict, runs a private
  copy of the binary (a `cargo test` once swapped it under a live run), limits
  attempts by token budget with wall-clock only as a safety net, and splits
  tasks into short and long. Two long coding tasks were added as the first
  variants of families (`unfamiliar-library`, `compaction-refactor`), so later
  variants can be held out as Self-Harness (arXiv 2606.09498) requires.

  Round 2 results (pass counts of 6, fixed build):

  | Task | 27B vLLM | 9B OpenRouter, thinking | 9B OpenRouter, `--fast` | 9B local oMLX |
  |---|---|---|---|---|
  | unfamiliar-library | 6 | 0 | 5 | 6 |
  | compaction-refactor | 3 | not run | 0 | 2 |
  | docx-styling | 3 | not run | 3 | 2 |

  The OpenRouter 9B's 0/6 was the provider ignoring the reasoning budget (24
  of 587 calls past 2,000, up to 8,329); oMLX enforces it exactly and the same
  model went 6/6. Settings depend on provider and model, not model alone. The
  local 9B's oMLX losses were mostly the 900s clock (7 of 10), which is why the
  limits are now tokens.

  Harness changes found, each tied to a measured failure:
  - Done: no rescue of tool calls from cut-off or brainstorming replies (16
    of the OpenRouter 9B's 17 "stuck" failures); warn once when a provider
    ignores the reasoning budget.
  - Done, kept: cap every reasoning budget at three quarters of the output
    room the request has (`be048d3`). Measured before/after on both models,
    compaction-refactor plus the 8 short tasks, 3 attempts each, token limits:

    | | 27B before -> after | 9B (oMLX) before -> after |
    |---|---|---|
    | compaction-refactor | 6 -> 5 of 6 | 4 -> 6 of 6 |
    | 8 short tasks | 44 -> 42 of 48 | 44 -> 40 of 48 |
    | replies cut off by length | 13 -> 7 | 0 -> 0 |
    | ...all reasoning, no answer | 2 -> 0 | 0 -> 0 |

    The mechanism works (all-reasoning cut-offs 2 -> 0). The pass rates are
    noise: the 9B never had a cut-off reply, so the cap barely touched it, yet
    it moved +2 and -4. That is the noise floor at 3 attempts per task. The
    27B's memory-convention guided 3/3 -> 0/3 was three runs out of the 20,000
    short-task budget in large windows the cap cannot reach. By Self-Harness's
    strict rule (no split worse) both would be rejected; kept anyway because
    the change only acts when room is under ~2,700 tokens and removed the exact
    failure it targets. **Lesson: before the accept/reject loop can decide
    anything, the suite needs more variants per family or more repeats, so a
    real 1-2 pass change stands out from noise.**
  - Todo: memory-convention guided needed 15,500 tokens on a pass; the 20,000
    short default is too tight for it (give it a declared budget, ~40,000).
  - Decide: a hard refusal ends the turn; returning an error instead would
    have saved 3 of the 27B's 6 docx-styling attempts (`cd /tmp/x && rm -rf *`).
  - Try: a missing-argument error that shows a filled-in example (the
    `--fast` 9B sent the same argument-less edit five times, 6 of 6).
  - Done (`28905c9`): per-model settings keyed by `provider/model` (#2). A
    model block can set `thinking-param` and `reasoning-budget-param`, so one
    gateway URL can front vLLM, oMLX and a hosted model at once.
  - Later: harder variants of unfamiliar-library (the 27B passed 6/6, so it
    cannot tell harness changes apart there).
- **Mark mid-turn steering as a redirect: tested, rejected (2026-11-14).** The
  worry was that a mid-turn message, as the latest user message, gets
  re-answered every step. All recorded sessions held 55 mid-turn messages;
  of the 252 replies with text that followed them, 23 (9%) opened with an
  acknowledgement, and the normal shape is one acknowledgement then work. Only
  the POS "spinning in circles" message repeated (5 of 7 replies), from a model
  already circling deep into a compacted session. Not a pattern, so nothing
  built and no probe run.
- **Unpin the Linux release runner** before `ubuntu-22.04` is retired.

## Deferred work and constraints

- **M12 internal role routing:** benchmark tooling first. Compare helper models
  with role-specific cost, latency, failures, and downstream task success before
  adding production configuration. Cheaper compaction/extraction/planning is an
  unproven benefit; existing `[agents].model` already selects worker models.
- **Workflows:** retain the goal of a TOML job replacing shell loops for dependent
  staged work, drawing on agent-line. A dependency graph can execute serially;
  concurrent workers and model swapping are separate choices. Reconcile older
  linear-only examples and worktree handoff before implementation.
- **Tabs and broad TUI refactoring:** deferred. The trace belongs in the main
  session window. Extract code as this feature needs it.
- **System-prompt replacement:** deferred. The pairing instruction is a bounded
  mode behavior, not a general prompt editor or a lightweight inference mode.

- **OS sandboxing:** tracked in [issue #2](https://github.com/bradleyd/worksmith/issues/2).
  Worktrees isolate edits for review; they do not restrict process authority.
  MCP remains use-at-your-own-risk. Approval gates are not a sandbox.
- **Worker integration:** worker MCP, dirty snapshots, non-Git copies, and
  automatic merging remain deferred. Isolated spawn requires a clean checkout;
  `--shared` is an explicit alternative. Spawning is user initiated.
- **Session retention:** pruning and automatic retention need a separate design.
  No silent deletion, legacy migration, or SQLite session index is enabled.
- **Prompt/cache changes:** production memory placement stays unchanged. The
  prior experiments did not establish a consistent latency or completed-task
  quality benefit. The next gate is completed tool-loop fixtures with observed
  or fixed provider routing, then cross-turn/compaction/resume coverage if
  placement moves. See [`docs/content/guide/prompt-cache-results.md`](docs/content/guide/prompt-cache-results.md).
  Do not repeat live experiments as setup work.
- **Metrics:** missing/partial usage remains unpriced. Historical sessions cannot
  recover missing prices or worker links; cache-discount billing remains deferred.
- **TUI extraction:** continue only when a feature forces it. Preserve ordering
  around worker completion, synthesis, approvals, checkpoints, mining, compaction,
  and turn completion.
- **Remote MCP (HTTP transport + OAuth):** not supported; only local stdio
  servers are. Asked for `https://mcp.privateemail.com/mcp`, which needs OAuth
  via `id.service.spaceship.com` (dynamic client registration and PKCE). Today's
  route is the third-party `mcp-remote` bridge as a stdio command, with
  `HOME = "HOME"` in its `env` so it finds its saved token. Native support means
  `rmcp`'s HTTP client transport plus a login, token store and refresh under
  the existing trust and approval gates.
- **MCP coprocesses orphaned on abnormal exit:** the SIGTERM/SIGINT/panic
  handlers (`install_abnormal_exit_handlers`, `src/tui.rs`) restore the terminal
  and call `process::exit`, which skips `Drop` and `shutdown`. Each MCP server
  runs in its own process group (`src/mcp/connection.rs`), so it keeps running.
  Approved fix, not yet built: a process-global registry of MCP pgids, added at
  connection start and removed on close, and the handler `kill(-pgid, SIGKILL)`s
  each before exiting. `kill -9` and OOM stay uncatchable. See
  `docs/decisions/0002-scope-of-the-abnormal-exit-fix.md`.

## Validation habit

Use scripted models and isolated test homes. Run `cargo test` and warning-clean
Clippy for implementation changes, plus meaningful PTY checks for affected UI.
Test the test: deliberately break the behavior a new guard claims to verify and
confirm it fails. Tool success or a vacuous validation is not proof of completion.
