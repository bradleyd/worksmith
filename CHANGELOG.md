# Changelog

## 0.9.0 — 2026-11-30

### Added

- Images, for models that can see them. Mention one with `@` like a file
  (`@~/Desktop/shot.png`), or let the model `read` one. PNG, JPEG, GIF, WebP,
  BMP, TIFF, and HEIC (through `sips` on macOS). Each is shrunk by area to
  about 2,000 tokens, since a phone screenshot capped at 1,024 tall came out
  471 wide and unreadable. The three most recent go with each request; older
  ones become a one-line note. Needs `vision = true` in the model's
  `[models.*]` block, and without it the warning says so.
- Copying from the TUI. In normal mode `y` copies what is under the cursor:
  the command, the code block, or else the message. `Y` copies the whole
  entry. `/copy [n]` copies a code block from the last reply without leaving
  the composer. OSC 52 works over SSH; Terminal.app, which ignores it, gets
  `pbcopy`.
- An end-of-turn reviewer (`[agent] review = true`, `review-thinking`,
  `/review`). After a turn that changed files, a second model call reads the
  request and a numbered diff and can send the agent back once with
  `path:line` findings. It runs on `[agents] model` when set, says why when it
  skips, and records what the agent made of each finding (`review outcome: 1
  fixed, 0 partly fixed, 1 rejected`). Off by default: on the 27B suites it
  changed nothing at 2 to 3 times the cost, and on the 9B it took 18 to 20 of
  21 at about 7 times the tokens.
- `thinking-param` and `reasoning-budget-param` per model, so one gateway in
  front of vLLM and oMLX can send each server its own budget field.
- `providers` per model, for OpenRouter: the hosts a model may run on, in
  order, with no fallback. For `qwen/qwen3.5-9b` with a 512-token budget only
  SiliconFlow held it (513 every time); the cheapest host, OpenRouter's
  default, reasoned to 1,077 to 1,358, and Darkbloom ran to the 2,048 cap.
- `--user policy.toml` for `--print` and `--mode json`: a scripted stand-in
  that approves what the policy names, answers checkpoint questions it
  matches, refuses everything else as before, and logs every question.
- When an edit's text is not found, the error shows the closest current lines
  with their numbers. 6% of edits in real sessions missed (36 of 582), and
  72% of those misses were followed by re-reading the whole file.

### Changed

- Thinking off also sends a 256-token budget where the provider has a
  `reasoning-budget-param`. Inkling-2-Mini on vLLM ignores Qwen's
  `enable_thinking`, so compaction, which always runs with thinking off,
  reasoned 1,737 to 3,070 of its 3,072 tokens: three summaries were cut off
  and one came back empty. On a replay of that session the summary now
  finishes. Models that obey the switch never reach the cap.
- Two more commands ask first, and headless runs refuse them:
  `git config --global` (or `--system`) writes, and starting `worksmith` with
  `--approve-all`. Both came from eval runs. A 9B playing a developer set the
  global git identity and added url rewrites that broke every remote on the
  machine; another launched copies of Worksmith with every approval off, and
  three of them deployed to production and rolled it back with nobody asked.
- MCP discovery takes plain tool names, a `tools` list to activate several at
  once, and a server alone to activate all its tools. `refresh` with no server
  uses the only one. An activated tool is described as a tool to call like
  `read` or `bash`, not through `mcp` and not as a shell command, and `bash`
  says the same when an `mcp__` command is not found. In the first office-day
  scenario, 18 of the 27B's 36 calls had been discovery.
- A tool call the model wrote as text, naming an MCP tool it never activated,
  is now passed through instead of dropped, and the reply says how to activate
  it. A 9B diagnosed an incident, wrote the rollback into its reasoning, and
  the turn ended with the fix never tried; on that incident it went from 0 to
  2 of 3.
- `--print` or `--mode json` with no prompt argument reads the whole of stdin
  as the prompt. It used to fall into the line REPL, and a piped review spent
  twenty minutes on a paid model answering one line at a time.
- A checkpoint question already answered in the turn gets the earlier answer
  back instead of interrupting you again.

### Fixed

- `config check` no longer reports an integer setting (`input = 0`) as
  dropped because the loaded value is a float.
- An unusable `[agents] model` is a notice in the TUI transcript, not text
  painted over the input box.

### Documentation

- README: images, copying, the reviewer, `--user`, the new asks, and the
  per-model keys. The configuration guide covers models that ignore the
  thinking switch and pinning OpenRouter hosts. `cargo test` now loads the
  README's `--user` policy example with the real loader, and it caught a key
  in the wrong place on the first run.

## 0.8.1 — 2026-11-15

### Added

- The `grep` tool runs on ripgrep's walker: parallel, honours `.gitignore`
  (even outside a git repo), and has no file cap. It takes optional `glob`
  (`*.rs`) and `ignore_case`. Over 45,000 files it took 0.7 to 0.9s, where
  bash `grep -rn` took 6.4 to 6.8s. The old walker stopped silently at 10,000
  files and could miss matches: 2 of 8 on that tree.
- The project's knowledge index builds in the background when a session
  starts, so the first search does not wait for it. `[knowledge] auto-index =
  false` turns it off. It never runs in a folder of projects, the home
  directory, or `/`.
- A warning, once, when a provider ignores the reasoning budget it was sent.
  OpenRouter's qwen3.5-9b reasoned past `reasoning.max_tokens = 2000` on 24 of
  587 calls, up to 8,329 tokens.

### Changed

- Knowledge search hits are headed `path:start-end` instead of a chunk number,
  so a hit can go straight to `read`. The index is rebuilt once on upgrade.
- The system prompt names `knowledge` with the other tools and says when to use
  it: topic words when the file is unknown, the `grep` tool (not bash) for an
  exact string.
- Compaction summaries put Goal and Unfinished first, cap Locations at 15
  lines, and get a budget of a twelfth of the window (1,024 to 3,072 tokens).
  All ten summaries in two long POS sessions had been cut off by a flat
  1,024-token cap before reaching what was left to do. A summary missing Goal
  or Unfinished is rejected and the history kept. The prompt no longer assumes
  the work is code.
- Every reasoning budget, a number or an effort level's, is capped at three
  quarters of the request's `max-tokens`, so a quarter stays for the answer.
  A fixed `thinking = 2000` in a squeezed window used to leave no room for one.

### Fixed

- Tool calls are no longer rescued from a reply that was cut off by the token
  limit, holds more than 8 calls, or repeats one. A 9B brainstormed 240 calls
  as text, 112 of them `rm -f chapter.docx`, and the rescue promoted them all.
- `.worksmith/.gitignore` keeps `knowledge.db*` out of commits.

### Removed

- `install.sh`. Build from source with `cargo install --path .`, which installs
  to `~/.cargo/bin`. The script's fast path copied the binary into
  `~/.local/bin`, where old copies outlived upgrades and shadowed newer
  installs; check there for leftovers with `which -a worksmith`.

### Documentation

- A configuration recipes page with complete configs for common setups.
  `cargo test` now parses every TOML example in the README and docs with the
  real config loader, and installs every skill example, so a renamed setting
  fails the build instead of a reader's copy.

## 0.8.0 — 2026-11-07

### Added

- The TUI groups the transcript by turn. Each message you send gets a root row
  quoting your text, with the turn's prose, tool activity, and checkpoints
  indented beneath it. The row shows `working` with the time so far,
  `waiting for you` during a checkpoint or approval, `done` with the elapsed
  time, or `ended` with the loop's reason. Enter in transcript navigation folds
  a turn; search opens a folded turn around its match. Labels quote the user;
  no model call produces them. Timing is the local clock around the live turn
  and is never shown for a turn this process did not run.
- A dropped connection partway through a reply is retried instead of ending
  the turn. Waits double from 2s (2, 4, 8, 16) across 5 attempts, about 30s,
  which covers wifi coming back after a laptop wakes. The partial reply comes
  off the screen before the retry, so the answer is not printed twice.
- An effort level (`/think low`, `thinking = "medium"`) also sends an enforced
  reasoning budget when the provider has a `reasoning-budget-param`: `low`
  1024, `medium` 4096, `high` 8192, `xhigh` 16384, capped at three quarters of
  `max-tokens`; `max` stays uncapped. On vLLM, Qwen 3.8 at `low` reasoned to a
  6,000-token cap with no answer; with the budget it stopped at 1,023 tokens
  and answered.
- A startup warning when Worksmith is launched in a folder that holds several
  repos (not a repo itself, two or more children are). Memory, knowledge and
  decisions are keyed by the launch directory and would be shared by all of
  them; the `knowledge` tool refuses to index there.

### Changed

- Model reasoning is hidden in the transcript by default. Ctrl+T shows it; the
  footer's `↻` count is unchanged. Requests and session records are unaffected.
- `max-steps` is a progress check, not a stop. A 50-step stretch that made
  successful edits inside the project earns another, up to 4 per turn. A
  stretch with no project edits, a mid-turn message from you, or the fourth
  stretch ends the turn. Scratch files outside the project and failed edits do
  not count.
- A session turn has a 150,000 completion-token budget by default (the 99th
  percentile of 758 recorded turns was 57k). `token-budget = 0` turns it off.
  The count now covers the whole turn instead of resetting per validation retry.
- The step-limit stop renders on the checkpoint channel with an alert, and an
  empty Enter continues the turn.
- Turn memory needs real overlap: a memory must share 15% of the shorter
  text's words, with common words ignored. One shared word used to be enough,
  and a 200-word brief pulled in unrelated notes on words like "people".
- Harness checkpoints put the evidence first and the question last, so a long
  tool dump cannot push the question off screen.
- `rust-version = "1.89"` is declared in `Cargo.toml`.

### Fixed

- Pairing checkpoint discussions distinguish Assistant, You, and System with
  bold labels and spacing, plus a border on every wrapped user-message line.
  Speaker separation does not rely on color; user text retains literal markup.
  Expansion, search, copying, and checkpoint behavior are preserved.
- The terminal is restored when Worksmith is killed or panics, instead of
  being left in raw mode with mouse capture on.
- Filing a decision outside a git repository no longer prints git's "not a
  git repository" error over the input box.

### Compatibility and limitations

- No configuration or session migration is required. A turn that used to stop
  every 50 steps can now run to 200; set `max-steps` or `token-budget` to bound
  it tighter.
- Qwen 3.8 accepts only `low`, `medium` and `xhigh`; `/think high` is rejected
  by the server with its own message. A provider without
  `reasoning-budget-param` gets the level alone, as before.
- Building needs Rust 1.89 or newer.

## 0.7.0 — 2026-09-11

### Added

- Pairing guidance in model requests and bounded follow-up discussion before
  continuing work; questions remain distinct from decisions.
- Expandable checkpoint discussions and tool call/result entries, with search,
  copying, colored diffs, and stable selection during streaming.
- Optional `elapsed_ms` in recorded/JSON tool results and completed TUI tool rows.

### Fixed

- Calls batched after a blocking checkpoint wait for a fresh model request that
  can incorporate the user's answer.
- Checkpoints no longer duplicate their question as raw tool JSON in the TUI.
- Bash and command validators preserve pipeline failures with `pipefail`.
- HTML extraction preserves headers and prose after skipped scripts and keeps
  UTF-8 offsets valid. Empty readable output is reported as a fetch error.

### Compatibility and limitations

- No new configuration or session migration is required; old tool results may
  lack durations. Measured timings include time waiting inside tool dispatch.
- `pipefail` changes shell exit-status behavior, including upstream SIGPIPE when
  consumers such as `head` close a pipe early. Explicit `|| true` still applies.
- Pairing is guidance plus bounded checkpoints. Resume uses configured pairing
  state; live toggles are not persisted. Turn grouping and worker trees are deferred.

## 0.6.0 — 2026-09-10

### Added

- Session and worker metrics with recorded cost, timing, context, and usage evidence.
- Interactive skill management and improved command overlays.
- Prompt-cache and memory-placement regression checks with documented measurements.
- Parent-only stdio MCP with explicit trust and approval gates, bounded discovery,
  retained results, and protection against replaying uncertain calls.
- Isolated worker Git worktrees with retained results, explicit diff/apply/discard,
  conservative conflict checks, and interruption recovery.
- Shared readable worker reports in the TUI, plain REPL, and CLI, including actual
  validation output and saved logs for successful and failed checks.
- Date-organized session directories with supporting files kept together.
- `worksmith sessions list` and ripgrep-backed `sessions search`, with inclusive
  date/range and project filters; no model or session database index required.

### Fixed

- UTF-8 continuation reads of retained MCP results now accept arbitrary offsets.
- Explicit worker diffs are colored and fully expanded in the TUI.
- Worker subprocess cleanup stops descendants on cancellation and completion.
- Session lookup, resume, memory mining, metrics, worker links, and supporting
  artifact paths understand both dated and legacy session storage.

### Compatibility and limitations

- Existing flat sessions remain readable and are neither moved nor deleted.
- Worktrees require a clean Git checkout; `--shared` explicitly opts out.
- MCP subprocesses and workers are not OS-sandboxed. Use MCP at your own risk.
- Session retention/pruning and OS-enforced sandboxing remain future work.
