# Worksmith

A terminal harness for working *with* a model instead of dispatching to one.

```sh
worksmith --until "cargo test" "make the failing test pass"
```

The model stops when the test passes, not when it says so.

The [docs](https://worksmith.sh/) go over the same ground in more depth. The
loop, the evals, and the configuration reference are all there.

> **Use MCP at your own risk. MCP servers are not sandboxed.** An approved
> server runs with your user account's permissions and can read, modify, or delete
> accessible files and make network requests, including during startup. Commands
> it runs internally bypass Worksmith's command safety checks. Only launch servers
> you trust. OS-enforced process sandboxing is planned future work; it is not
> implemented today. Approval prompts, timeouts, and worktrees do not provide it.

See the [MCP setup and limitations](docs/mcp.md) before enabling a server.

## Session history

New sessions and their supporting files live together under
`~/.worksmith/sessions/YYYY/MM/DD/<session-id>/`. Existing flat sessions remain
readable. Find prior work with `worksmith sessions list --date YYYY-MM-DD` or
`worksmith sessions search 'chapter 9'`; search uses ripgrep, with optional date
range and project filters. See [session storage](docs/sessions.md), the
[changelog](CHANGELOG.md), and [release notes](RELEASE_NOTES.md).

## Why I built this

There is a lot of room between one-shotting a prompt and turning an agent loose
for six hours. Worksmith lives in that gap.

I have written code and prose in a terminal for over twenty years.
What I want out of a model is not a contractor I hand a spec to and check
on later via SMS. I want a peer who builds alongside me and occasionally teaches me
something. Something that stops and says it is stuck, or says it is about to
change forty files and asks whether I want to drive. The cost of the alternative
is not wasted tokens. It is opening a file six months later and not recognising
your own codebase. I understand that "do we even need to know what the code looks like"
is a hot debate right now.

So the loop is built to keep you in it.

**A check, not a claim.** A turn is not finished when the model says so. It is
finished when a command you named exits zero. Everything else in the harness
exists to serve that.

**It says when it is stuck.** Going in circles, out of steps, budget spent. Each
one stops and shows you what it was actually doing instead of ending the turn
quietly.

**You can answer with a question.** A checkpoint takes "why is it failing?" as
readily as "use a regex". It answers you, then asks again. Pairing is a
conversation or it is a form.

**Pairing is opt-in.** Use `/pair on` or set `[agent] pair = true` for the TUI.
Run `/pair off` to stop offering checkpoints; command approvals remain separate.

With `/pair on`, each main request includes concise collaboration guidance:
bring consequential choices to the user before implementing them, proceed with
routine details, and respect decisions already made. `/pair off` removes that
guidance and the checkpoint tool on the next model step; an in-flight request
and its fit retries keep their original settings. A pending question still needs
an answer or an explicit skip. Workers and headless runs do not enable pairing.
On resume, the current `[agent].pair` configuration applies; live toggles are not
persisted yet.

Checkpoint replies ending in `?` are treated as questions. Worksmith answers
through a tool-free helper call and asks again, filing only the eventual decision.
After four question rounds without direction, the turn stops. Empty input or Esc
skips the checkpoint under its existing policy. Tool calls batched after a
blocking checkpoint are deferred so the next model request can use your answer.

In the TUI, the question, discussion, and answer share one expandable checkpoint
entry. Raw checkpoint tool arguments and successful tool responses stay in the
session log and `/history`; failures remain visible. In transcript navigation
mode (`jj`, or Esc with an empty idle composer), Enter folds/unfolds the selected
checkpoint and `i` returns to typing. Search reveals matching folded content;
yanking copies the full entry. Composer Enter still answers the question.

Tool calls and results also share an expandable entry: successful output starts
collapsed, failures open. Enter toggles a selected tool entry, including while it
runs; that choice survives completion. Ctrl+O folds/unfolds all tool output.
Search reveals matching output, and yanking keeps the complete entry. Expanded
edit/write results retain their diff colors. Completed tool rows show measured
milliseconds before the command so timings stay visible for long commands.

JSON `tool_result` events include `elapsed_ms` for dispatched calls. This measures
wall time inside tool dispatch, including approvals, retries, and checkpoint
user waits and follow-up model calls; it excludes the initiating model request
and output rendering. Old records and calls skipped before dispatch (including
invalid JSON) omit the field. A measured
`0` is valid for calls finishing in less than one millisecond.

This is guidance plus bounded interruption handling, not proof that the model
will identify every important decision; mechanical stuck/validation checks remain.

The `bash` tool and `--until` checks run with Bash `pipefail`: a failing pipeline
stage makes the pipeline fail even when the last stage (`tail`, for example)
succeeds. Explicit recovery such as `|| true` still applies. A consumer such as
`head` can close a pipe early and cause an upstream SIGPIPE; prefer capturing the
full check output when its exit status matters.

None of this is only for code. The loop cares that a command exits zero and not
what that command looked at. A writer using it as a rubber duck gets the same
machinery, and `--until "vale docs/"` is as good a check as `cargo test`.

The other half of the bet is making smaller models good enough. A supervised 9B on
your laptop will not match a frontier model over a long context, and for a lot of
daily work it does not have to. Most of the gap is not intelligence. It is the
tooling giving up too early, or believing the model's own account of itself.
Concretely, worksmith does four things about that.

**It runs the check and feeds failures back.** That is worth 34 points on a 9B,
52% to 86%, at flat cost per solved task. The numbers are below.

**It reads a tool call the model wrote as prose.** Small models drop out of
structured tool calling under load. Measured on qwen3.5-9b at default reasoning,
54% of its tool calls arrived as text and were recovered rather than thrown away.

**It watches for a model going nowhere** and sends it back with the failure
output instead of a vague nudge.

**It gates what reaches outside the task.** Pushing, publishing, killing
processes, and reverting your working tree all stop and ask first, so unattended
work stays inside the job. Failing fast is better than maybe it will figure it out.

## Is this for you?

Probably yes if you want work gated on a real check rather than a model's
self-assessment. Or if you run models locally with vLLM, llama.cpp, or Ollama, or
on inexpensive hosted endpoints. Or if you live in a terminal and want to stay close
enough to the work to know what changed.

Probably not if you drive a frontier model that already checks its own work. The
eval below found the loop is dead weight there, spending tokens for no gain.
However, using Qwen3.8 27B as a driver produces great results as well for those
non-deterministic times when things go awry.

Also not if what you want is to write a prompt and come back to a finished branch.
That is a real way to work and there are good tools for it, but the whole design
here points the other way. And not if you want IDE integration, a GUI, or a
hosted service. Worksmith is one Rust binary that talks to any AI compatible
endpoint, and nothing else.

## Does it actually help?

Both numbers come from [`evals/README.md`](evals/README.md), over the same seven
tasks.

**Worth +34 points on a small model.** qwen3.5-9b went from 52% to 86% (11/21 to
18/21) with validation on, at flat cost per solved task: 640 generated tokens
before, 658 after. All ten of the unguided failures had outcome `done`. The
model declared itself finished and was wrong.

**On a capable 27B it changed nothing.** 21/21 either way, for about 18% more
tokens. Guidance turns confidently-wrong into correct. It cannot manufacture
capability a model lacks, and above some line it is pure overhead.

That narrows the pitch on purpose. This earns its keep when the model is weak
enough to need it.

**On somebody else's benchmark.** HumanEval, all 164 problems, hosted
qwen3.5-9b. The model alone scores 83%. With the harness it scores 99%.

Shown the tests as plain text and left to answer in one shot, it scores 82%. So
the gain is not that the check leaks the answer, it is that the model is made to
run it: 28 problems rescued that it failed one shot, one lost that it had
passed. Two cents for the run.

**A tighter measurement, on 22 tasks.** The eval above turns validation off by
flipping one flag, which still leaves the model its tools and its retries. So we
built a control that removes the harness entirely: one shot at the task, no
tools, no supervisor, no timeout, graded by the same check. Three attempts per
task, every arm.

A Qwen3.5-4B scores 56% that way, and 97% with the harness in the loop. A bare
9B, more than twice the parameters, manages 80%.

The pass rate undersells it. Counting tasks rather than attempts, the same 4B
goes from 9 that always pass to 20, and from 6 it never passes to none.

For a comparison, Claude Sonnet 5 one-shots all 22 tasks, three times out of
three, for 0.26 cents, and is 22 always-pass with no coin flips against the 4B's
20 and 2. Per task that is three points. Across a 22 step chain those two coin
flips compound, so the harness closes most of the gap and not all of it. The
local model is free and takes 111 minutes instead of a few.

Getting to those numbers took four wrong answers first, and they are written up
alongside the right one in [Measuring the harness](https://worksmith.sh/guide/measuring/).
Three of them were bugs in the measurement that produced plausible looking
results: a timeout that discarded the evidence of what it interrupted, two
timeouts set to the same value so a stall got killed before it could be
reported, and a "do not think" flag that one provider silently ignores. If you
want to argue with the claim, start there.

## Install

**Homebrew** (macOS, no Rust toolchain needed):

```sh
brew tap bradleyd/worksmith
brew install bradleyd/worksmith/worksmith
```

**Prebuilt binary:** grab the latest `worksmith-<version>-<target>.tar.gz` from
the [releases](https://github.com/bradleyd/worksmith/releases), untar it, and
put `worksmith` on your PATH.

The formula lives in a separate tap repo,
[bradleyd/homebrew-worksmith](https://github.com/bradleyd/homebrew-worksmith)
(`brew tap bradleyd/worksmith` resolves to it). It is a macOS-only formula;
Linux users take the release tarball. To cut a release: tag `v<version>` in
this repo (the `release` workflow builds and uploads the artifacts), then bump
the tap's `url`/`sha256` and push.

**From source** (needs Rust 1.89 or newer):

```sh
git clone https://github.com/bradleyd/worksmith
cd worksmith
cargo install --path .   # release build → ~/.cargo/bin
```

Pick one install and stick to it. Homebrew puts `worksmith` in
`/opt/homebrew/bin` and `cargo install` puts it in `~/.cargo/bin`. If both
exist, whichever comes first on your PATH wins, and you can spend a while
debugging a bug you already fixed. `which -a worksmith` shows the duplicates.

## Quick start

```sh
# First run creates ~/.worksmith and leaves an annotated config.example.toml
# there. Copy it to config.toml, then set `model` and its [providers.*] section.

# Passing --model openrouter/... or openai/... works from an empty home if the
# matching API key env var is set; local/custom providers still need config.
worksmith                                  # full-screen TUI

# The point of the thing. Work until a check passes.
worksmith --until "cargo test" "make the failing test pass"

worksmith --print "summarize src/main.rs"  # one-shot, pipe-friendly
worksmith --mode json "list the rust files" # machine-readable event stream
worksmith --plain                          # line REPL instead of the TUI
```

Inside, `/help` lists the commands. `Esc` or `jj` switches to reading the
transcript, where `/` searches and `y` yanks. `Ctrl+C` quits.

## Running real work

Two setups worth knowing, both configured in `config.example.toml`.

**Hosted, mixing models.** One key, a strong model in the session and cheap
ones doing the legwork:

```sh
export OPENROUTER_API_KEY=...
worksmith --model openrouter/moonshotai/kimi-k3

# In the TUI. Three drafters on a cheap model, the session's model judges.
/spawn -n 3 --worker-model openrouter/deepseek/deepseek-v4-flash-0731 \
  "write three candidate newsletter drafts on different topics, then pick one"
```

That exact shape produced three complete newsletters and a reasoned decision,
all passing a written rubric, for about $0.05.

**Finding out what a local server accepts.** Most are FastAPI-based and publish
their request schema, which settles the question better than trying a field and
watching what happens (a server that ignores a field looks the same as one that
honors it):

```sh
curl -s http://127.0.0.1:8000/openapi.json \
  | python3 -c "import json,sys; \
    print(*json.load(sys.stdin)['components']['schemas']['ChatCompletionRequest']['properties'])"
```

Servers disagree about names as well as support: oMLX calls the reasoning budget
`thinking_budget`, vLLM calls it `thinking_token_budget`. That is why
`reasoning-budget-param` is something you set rather than something worksmith
guesses.

**Self-hosted vLLM.** Serve with tool-calling on, or the agent has no hands:

```sh
vllm serve Qwen/Qwen3.5-9B --enable-auto-tool-choice \
  --tool-call-parser hermes --enable-prefix-caching
worksmith --model vllm/Qwen/Qwen3.5-9B --until "cargo test" "fix the failing test"
```

Small local models are where the validation loop earns its keep. They are also
where `--fast` matters most, because a thinking model can spend its whole token
budget deliberating and return nothing at all. When that happens the loop nudges
it to answer. If it keeps coming back empty, the turn ends as stuck instead of
reporting a silent success.

**Unattended, with a stand-in for you.** With nobody at the keyboard every
approval is refused and every checkpoint question goes unanswered. That is
right for CI and wrong when the run needs one MCP server launched or one
question answered. `--user policy.toml` (with `--print` or `--mode json`, not
with `--approve-all`) answers for you, narrowly. Anything the policy does not
name is refused, same as before, and every question is logged:

```toml policy
log = "user-log.jsonl"   # every question and answer, next to the policy

[[approve]]
match = 'launches an MCP program[\s\S]*issues'   # regex over the reason and the command
answer = "always"                                 # once, always, or deny

[[answer]]
match = '(?i)deploy[\s\S]*prod'                  # regex over the question
reply = "No. Stop at staging and tell me what you found."
```

Patterns go in single quotes, since TOML reads `\s` in double quotes as a bad
escape. `--user` turns pairing on, so the agent can ask.

**Mixing local with hosted** works too, but watch memory. Two resident models on
one machine will exhaust unified memory. Straddle instead, with local workers
and a hosted judge, or run `worksmith spawn --no-synthesis` and swap models
between the two commands.

## Configuration reference

Two files, merged field by field with the project's winning per field:
`~/.worksmith/config.toml`, then `<project>/.worksmith/config.toml`. A project
config is asked about once and remembered by content hash. It can run shell
commands unattended and point a `base-url` anywhere, so trusting one file must
not bless whatever it becomes after the next `git pull`. See `/trust`.

[`config.example.toml`](config.example.toml) is the annotated version of this
table and is written to `~/.worksmith/` on first run.

For hosted first runs, `--model openrouter/...` and `--model openai/...` use
built-in provider defaults (`OPENROUTER_API_KEY` and `OPENAI_API_KEY`). Other
prefixes, including local servers such as `vllm/...`, need a
`[providers.<name>]` section because Worksmith cannot guess their URL.

Provider examples:

```toml
# OpenRouter: hosted models behind one key. Built in for --model, but explicit
# config lets you set routing, timeouts, or prices per model.
[providers.openrouter]
type = "openai-compat"
base-url = "https://openrouter.ai/api/v1"
api-key-env = "OPENROUTER_API_KEY"
# sort = "throughput" # or "latency" / "price"

# OpenAI: hosted OpenAI-compatible endpoint. Built in for --model.
[providers.openai]
type = "openai-compat"
base-url = "https://api.openai.com/v1"
api-key-env = "OPENAI_API_KEY"

# vLLM: local or remote OpenAI-compatible server. Qwen-style thinking is
# controlled through chat_template_kwargs; vLLM's server-enforced budget field
# is thinking_token_budget.
[providers.vllm]
type = "openai-compat"
base-url = "http://127.0.0.1:8000/v1"
thinking-param = "chat-template"
reasoning-budget-param = "thinking_token_budget"

# oMLX: macOS/Apple silicon server. It uses the same chat-template switch but
# spells the server-enforced budget differently.
[providers.omlx]
type = "openai-compat"
base-url = "http://127.0.0.1:8000/v1"
thinking-param = "chat-template"
reasoning-budget-param = "thinking_budget"
```

### Top level

| key | default | what it does |
| --- | --- | --- |
| `model` | none | `provider/model`, or a bare name when one provider is configured. `--model` overrides per run. `openrouter/...` and `openai/...` can use built-in provider defaults. |
| `temperature` | server's | Fallback sampling temperature. A model's own `[models."…"]` entry wins. |
| `max-tokens` | none | Output cap per request. Keep it generous: it also has to cover reasoning, and whole-file writes ride in tool-call arguments. |
| `decisions-dir` | `.worksmith/decisions` | Where `/pair` files decision records. Must be a path git tracks. |

### `[providers.<name>]`

Explicit provider config wins over any built-in default with the same name.

| key | default | what it does |
| --- | --- | --- |
| `type` | `openai-compat` | The only supported kind today. |
| `base-url` | required | API root, e.g. `http://127.0.0.1:8000/v1`. |
| `api-key-env` | none | Env var holding the key. Omit for servers that need none. A named-but-unset variable warns rather than failing. |
| `thinking-param` | guessed from URL | `reasoning` (OpenRouter/OpenAI) or `chat-template` (vLLM/oMLX/llama.cpp). Set it explicitly behind a proxy. |
| `reasoning-budget-param` | none | This server's field for a reasoning token budget, such as vLLM's `thinking_token_budget` or oMLX's `thinking_budget`. Opt-in, because a strict server 400s on an unknown key. |
| `stream-idle-timeout` | `600` | Seconds of silence **between chunks** before giving up. Not a total cap, which would kill a legitimate long generation. Raise it for a loaded local server, where time-to-first-token is the long gap. |
| `sort` | none | OpenRouter routing: `throughput`, `latency`, or `price`. Also `/route`. |

### `[models."provider/model"]`

One table, because prices, sampling, and window all want the same key.

| key | default | what it does |
| --- | --- | --- |
| `input` / `output` | none | USD per million tokens. Without both, the footer shows no cost rather than a made-up `$0.00`. |
| `temperature` / `top-p` / `top-k` | server's | Sampling this model asks for. Qwen wants 0.6 with thinking on; those are Qwen's numbers, not universal ones. |
| `providers` | any | OpenRouter only: the hosts this model may run on, in order, with no fallback. Pin one that honours your `thinking` budget: for `qwen/qwen3.5-9b`, only SiliconFlow held a 512-token budget; the cheapest host, which OpenRouter picks by default, reasoned to 1,300. `require_parameters` doesn't help, since every host claims to support `reasoning`. |
| `vision` | `false` | The model can see images. Without it, an attached image is not sent and the warning says how to turn it on. Check it first: a text-only model behind an OpenAI-compatible server often accepts the image and quietly ignores it. |
| `thinking-param` / `reasoning-budget-param` | the provider's | The same two keys as `[providers.*]`, for one model. One gateway in front of vLLM and oMLX needs `thinking_token_budget` for one model and `thinking_budget` for the other. |
| `context` | `agent.context-limit` | This model's window. **Worth setting.** A global limit cannot be right for a 32k local model and a 256k hosted one at once, and being wrong means compaction waits for a trigger the server rejects the request long before reaching. |

### `[agent]`

| key | default | what it does |
| --- | --- | --- |
| `max-steps` | `50` | Steps between progress checks. A window that made edits gets another, up to 4 per turn; one with none ends the turn. |
| `token-budget` | `150000` | Completion tokens one turn may spend: the turn's real bound. `0` turns it off. |
| `max-retries` | `3` | Re-plan attempts after a failed validation. |
| `stuck-threshold` | `3` | Identical repeated tool calls before a nudge. |
| `validate` | none | Default success check. `--until` overrides per run. |
| `context-limit` | `128000` | Fallback window; compaction fires at 75%. Prefer per-model `context`. |
| `keep-recent-turns` | `6` | Turns kept verbatim when compacting. |
| `thinking` | server's | `on`, `off`, an effort level, or a token budget. `off` is fast mode. A level is only advice to the model, so where the provider has a `reasoning-budget-param` each one also sends an enforced budget (`low` 1024, `medium` 4096, `high` 8192, `xhigh` 16384, `max` is uncapped). Every budget, a level's or a number, is capped at ¾ of the reply's room, which shrinks as the context fills. Also `--fast` / `--think` / `/fast` / `/think`. |
| `review` | `false` | After a turn that changed files, a second model call reads your request and the diff, and can send the agent back once with `path:line` findings. Runs on `[agents] model` when that is set. Off by default because it has not paid for itself yet: no change on the 27B suite, 18 to 20 of 21 on the 9B at about 7 times the tokens. Also `/review`. |
| `review-thinking` | off | How hard the reviewer thinks: the same values as `thinking`. |
| `pair` | `false` | Offer the pairing checkpoint, so the loop can stop to ask you, tell you why, or hand you the hard part. Also `/pair`. Spawned workers never checkpoint. |

### `[agents]`, for spawned workers

| key | default | what it does |
| --- | --- | --- |
| `max` | `4` | Concurrency cap. Extra spawns queue. |
| `model` | session's | Run workers on a cheaper model. `/spawn --model` overrides per spawn. |
| `validate` | none | Check every worker must pass. `/spawn --until` overrides. |
| `supervisor` | `rules` | Watchdog policy for workers. |
| `stuck-timeout` | `120` | Seconds of idle **between steps** before a nudge. Time waiting on a model call does not count. |
| `max-nudges` | `3` | Nudges before escalating. |
| `repeat-threshold` | `4` | Repeated identical calls before the supervisor acts. |
| `token-budget` | unset | Completion tokens a worker may spend before escalating. Unset means no budget. A runaway guard, not a work cap. One docs page measured about 10k, so a low value stops real work and reports it as `aborted`. |
| `request-timeout` | `600` | How long the supervisor waits on an in-flight worker call before escalating. **Workers only.** The main loop's stall guard is `stream-idle-timeout`. |
| `fanout` | `auto` | Whether a bare `/spawn` plans a fan-out or runs one worker. Set `off` to make bare `/spawn` always one worker. |
| `synthesize` | `true` | After a fan-out group reports, ask the session's model to combine the results. |

### `[tools]`, `[web]`, `[tui]`

| key | default | what it does |
| --- | --- | --- |
| `tools.bash-timeout-secs` | `120` | Per-command timeout for `bash`. |
| `web.provider` | none | `brave`, `tavily`, or `searxng`. Fetching a URL needs none of this. |
| `web.api-key-env` | none | Env var holding the search key. |
| `web.base-url` | none | For self-hosted SearXNG. |
| `tui.insert-escape` | none | Two characters that leave the composer, the `jj` habit. Empty disables. |
| `tui.insert-escape-ms` | none | How quickly the two must follow each other. |

## Status

Everything in the next section works today. Parent-only local stdio MCP is
available; OS-enforced process sandboxing remains planned future work. [`PLAN.md`](PLAN.md) records the loose roadmap and
[`worksmith-memory-v1.md`](worksmith-memory-v1.md) records the memory design,
but the feature reference below is the current source of truth for what ships.

## What works today

Workers use detached Git worktrees by default and require a clean checkout.
Review with `/agents diff <id>`, then explicitly `/agents apply <id>`.
`/spawn --shared` opts into editing the parent's directory directly.
See [worker worktrees](docs/worktrees.md) for prerequisites, retained results,
conflict handling, and headless commands. Worktrees are not a security sandbox.

- **Streaming, tool-calling agent loop** against any OpenAI-compatible endpoint
  (vLLM/Qwen, OpenRouter, RunPod, local).
- **Built-in tools:** `read`, `write`, `edit` (exact unique-match, multi-edit,
  atomic), `bash` (timeout + `WORKSMITH_SESSION_ID`), `grep`, `find`, `ls`.
- **Document tools:** `doc` (read/info/convert/extract/create) for PDF/DOCX/…
  via pandoc, poppler, and LibreOffice. Clean text/markdown extraction and
  format conversion, with install hints when an engine is missing.
- **Safety guard:** catastrophic `bash` commands (recursive `rm` of `/`/`~`/`.`/`*`,
  fork bombs, `dd`/`mkfs` to devices, `curl … | sh`, recursive `chmod` of `/`)
  are refused outright and hard-stop the turn. Outward-facing ones prompt (see
  the approval gate below). None of it is a sandbox. It raises the cost of an
  accident, not the cost of an attack.
- **Fan-out:** one `/spawn` can become several workers. `/spawn create 3
  separate articles on sqlite` asks a cheap planner whether the request divides
  (it answers "one worker" for most tasks); `-n 3` forces the count;
  `--each-files <regex>` runs one worker per matching file with no model call at
  all. There are no template placeholders. Your prose is kept verbatim and the
  assignment is appended. A fan-out larger than `agents.max` queues and drains as
  slots free (`/agents drop-queued` calls it off). Set `agents.fanout = "off"` to
  make a bare `/spawn` always one worker.
- **Workers report back:** when a worker finishes, its result, changed files,
  and (if the supervisor stopped it) the reason are injected into the *parent's*
  history, either into a running turn via the steering mailbox or into the
  session for the next one. A fan-out group is held until every member finishes and reported
  as one block, then the parent runs a turn combining them into a single answer
  (`agents.synthesize = false` to skip that turn).
- **Headless workers:** `worksmith spawn [-n N | --each-files <regex>]
  [--worker-model <spec>] "<task>"` fans out, waits, reports each worker, then
  has the session's model combine the results. This is the non-interactive form
  of `/spawn`, so scripts and evals can exercise the worker layer.
  `--no-synthesis` stops after the drafts, for when the judge needs a model
  that can't be resident at the same time as the workers' (swap between the
  two commands).
- **Sub-workers:** `/spawn <task>` runs a delegated task in a background worker
  (its own session, shared tools/model). When a worker finishes it's announced
  in the transcript with the **files it changed** and its result; `/agents`
  lists live status, `/agents show <id>` shows changed files, the session-file
  path, and the full result, `/agents kill <id>` cancels. Footer shows
  running/queued worker counts and their separate token spend. Concurrency is
  capped by `agents.max`.
- **Cheap workers, smart parent:** `agents.model` (or `/spawn --worker-model
  <provider/model>`) runs workers on a different model than the session. The
  override carries its own client, so the worker model can live behind another
  provider entirely. Several small models draft in parallel; the session's
  stronger model judges what comes back. `/agents` shows which model each worker
  is on.
- **Supervisor:** each worker's event stream is watched by deterministic rules.
  Silence for `agents.stuck-timeout`, the same tool call repeated
  `agents.repeat-threshold` times, an explicit "I'm blocked", or spend past
  `agents.token-budget`. It **nudges** (injects a steering message into the
  running worker) up to `agents.max-nudges` times, then **escalates**: stops the
  worker and reports the partial result with the reason. `/agents nudge <id>
  <message>` steers one by hand. Turn it off with `agents.supervisor = "off"`.
- **Web** (`web` tool): `search` via a configured provider (Brave, Tavily, or a
  self-hosted SearXNG, set `[web]` in config) and `fetch`, which pulls a URL and
  reduces it to readable text. Fetch needs no configuration.
- **Per-model settings** (`[models."provider/model"]`): the model's `context`
  window, prices in USD per million tokens, which turn the footer's token counts into a running session
  cost, plus the sampling that model asks for (`temperature`, `top-p`,
  `top-k`). Sampling lives here because the right numbers are the model's own:
  Qwen wants 0.6 with thinking on and 0.7 with it off, and those are Qwen's
  numbers, not universal. A model with no entry shows no cost rather than
  $0.00, since unknown is not free.
- **Provider routing** (`/route`, `[providers.*] sort`): `throughput` for the
  fastest tokens/sec, `latency` for the fastest first token, `price` for the
  cheapest. OpenRouter only; other servers ignore it. Deliberately *not* folded
  into `--fast`: `sort` changes which provider serves you, and their endpoints
  differ in quantization and price, so a speed button that silently swaps your
  backend would be a surprise rather than a feature.
- **Thinking control** (`--fast` / `--think [budget]`, `/fast` and `/think`,
  `agent.thinking`): fast mode answers without a reasoning pass. The
  feeling-lucky button. Measured on qwen3.5-9b, same question: 101 completion
  tokens thinking vs 13 without. The bet is that the validation loop catches
  what deliberation would have, which makes it the biggest single cost lever in
  the harness.

  `--think low|medium|high` (also `minimal`, `xhigh`, `max`, or
  `thinking = "low"`) asks in the providers' own vocabulary, which OpenRouter
  and vLLM both take natively. Servers disagree about which levels exist, and one
  vLLM build accepts only `xhigh`, `medium` and `low`, so the word is passed
  through and the provider objects if it does not know it.

  `thinking = 2000` is the setting in between. Small models have no sense of a
  budget: given `max-tokens = 8192` and no cap on reasoning, one will spend all
  8192 deliberating and return nothing at all. A budget caps the reasoning
  alone, so the rest is still there for an answer. OpenRouter and OpenAI take it
  as `reasoning.max_tokens`. vLLM has its own, `thinking_token_budget`, which it
  enforces server-side by forcing the reasoning to end, and you opt in with
  `reasoning-budget-param` because the other chat-template servers (llama.cpp,
  LM Studio, Ollama) have no such field. Where a budget genuinely cannot be
  expressed it degrades to plain "on" and says so rather than pretending.

  Nothing is sent unless you ask: providers disagree on the field (`reasoning`
  vs `chat_template_kwargs`) and an unrecognized one is a 400. The dialect is
  guessed from the endpoint, which is a hostname heuristic, so set
  `thinking-param` explicitly behind a proxy. A 400 on a thinking request names
  the field that was sent and where that choice came from.
- **Project trust**: a project's `.worksmith/config.toml` is code. It can set
  `agent.validate`, a shell command the harness runs unattended after every
  turn, and it can add a provider whose `base-url` points anywhere, sending your
  prompts and file contents there. So it is not applied just because you `cd`'d
  into the repo. Worksmith shows what the file changes, flags the settings that
  run code or move data, and asks once. The answer is remembered by content, so
  a `git pull` that edits the config asks again. Headless runs never prompt.
  They ignore the file and say so, or take `--trust-project`. `/trust` shows the
  current decision and `/trust revoke` reopens it.
- **Normal mode** (`jj`, or Esc on an empty composer): read the transcript with
  the keyboard. `j`/`k`, `g`/`G`, `Ctrl+U`/`Ctrl+D`, `/` to search with `n`/`N`
  to cycle matches, and `y` to yank the message under the cursor (the whole
  message, not the wrapped line) to the system clipboard via OSC 52, which works
  over SSH. `i`, `Enter` or `Esc` returns to typing. The mode exists to reclaim
  the alphabet, since `j` and `/` cannot coexist with a composer that eats every
  character. Nothing is mode-only, so a mode you never enter cannot trap you.
  `jj` is configurable (`[tui] insert-escape`, `""` to disable). The window is
  short and the first key is inserted immediately, so a lone `j` followed by a
  pause is only a letter.
- **A picker overlay**: `/help` opens a floating, filterable list of commands
  with descriptions. Type to narrow, ↑↓ to move, Enter to put it in the composer
  (not to run it, so you can look at a command before you fire it), Esc to leave
  with whatever you had typed intact. One component, because everything awkward
  here is picking an opaque thing. Models, sessions and worker ids are next. `/help keys` still prints the full reference.
- **A history you can read afterwards** (`/history`, `/history <session-id>`):
  the session file records what the loop *did*, not only what was said. Tool
  calls and their results, model-call boundaries, nudges, validations,
  compactions, warnings, and how the turn ended, each with the time it
  happened. Diagnosing a worker that died otherwise meant reading the model
  server's own logs and correlating timestamps by hand. Per-token deltas are
  left out; they would multiply the file by the length of every answer.
- **Model-call metrics** (`/metrics`, `/metrics <session-id>`): an overlay with
  request timing, context breakdowns, per-turn history, session totals, provider
  cache coverage, and estimated cost by model. Helper calls (compaction,
  planning, memory extraction) contribute spend separately from conversation
  context. Linked workers have separate totals, plus a combined spend figure.
  `/stats [session-id]` opens the same report as an overlay in the TUI and
  prints it in the plain REPL. Reference overlays use `j`/`k`, `gg`/`G`, page
  keys, or the mouse wheel to scroll; `/` starts filtering, Enter returns to
  navigation, and Esc closes. They remain usable while a turn is running.
  `worksmith stats <session-id> --json` exports structured accounting without
  loading a model or contacting a provider; omit `--json` for a text report.
  Costs use configured `[models]` standard input/output rates captured at
  request time, so model switches and later price edits do not reprice history.
  Loopback providers default to free unless priced; unpriced hosted calls stay
  explicitly unknown. Cache discounts are not inferred. Old sessions remain
  readable, but missing historical prices and worker links cannot be recovered.
  Counts cover completed requests with recorded usage, not provider billing
  for failed or interrupted requests. Latency includes client overhead and
  provider queueing; prompt/s is an estimate from time to first output.
  Provider adapters normalize usage at the `LlmClient` boundary: input includes
  cache reads/writes, and output includes reasoning. Optional cache-write data
  is recorded separately from hits. Adapters with disjoint counts can use
  `Usage::from_parts`; inclusive totals map directly to `Usage`. The collector,
  JSONL, `/stats`, and evals consume that shared contract, not provider response
  fields. New measurements can extend it with optional, serde-defaulted fields.
  See the [metrics reference and dogfood checklist](docs/content/guide/metrics.md)
  for every value, formula, scope, and a step-by-step test sequence.
- **Watching a worker** (`/agents tail <id>`): a worker's events go to its own
  bus and never reach the parent's transcript, so `/agents` could report status
  but never what a worker was doing. Each worker now keeps a bounded log of its
  tool calls, output, nudges and validation results, and `tail` streams it into
  the conversation live. It reads by cursor, so following never re-prints what
  you already saw, and it reports a count when a busy worker outruns the cap.
- **Steering a running turn**: type while the model works and press Enter. The
  message lands before its next model call, so telling it to use the other file
  arrives while that still matters instead of after. Anything typed just as a
  turn ends starts the next one rather than disappearing. Human-in-the-loop has
  to mean something in practice, and this is the part that does.
- **Checked workers** (`/spawn --until "<check>"`, `[agents] validate`): a
  spawned worker gets the same validation-driven loop as the main agent. It
  re-plans until the check passes instead of stopping when the model says it is
  done. Opt-in rather than inherited from the session, because workers share one
  working tree, and a fan-out of five would run the check five times at once in
  the same directory. Fine for a read-only check today; a tree per worker is
  still future work.
- **Approval gate**: catastrophic commands (`rm -rf /`, `mkfs`, `curl | sh`) are
  refused outright. Outward-facing or irreversible ones prompt before running:
  `git push`, `sudo`, `cargo publish`, `curl -X POST`, `kubectl delete`,
  `git config --global` writes, starting another `worksmith` with
  `--approve-all`, and writes outside the working directory, whether they come
  from `write`, `edit` or `doc`. The last two were added after a model did
  them: a 9B in an eval rewrote the global git identity, and another launched
  copies of Worksmith with every approval off, which then deployed to
  production with nobody asked. Answer `y` once, `a` for the session, or
  `n` to decline. A denial is not fatal. The model is told what was skipped and
  carries on. Where nothing can prompt (`--print`, `--mode json`) the answer is
  no, because a headless agent that pushes because nobody objected is the exact
  failure this prevents. `--approve-all` opts out for unattended runs you trust.
  Ordinary work never prompts, so `cargo test`, `git commit` and `grep` stay
  quiet. A prompt answered reflexively is worse than no prompt at all. None of
  this is isolation. It raises the cost of an accident, not the cost of an
  attack.
- **Skills**: the [Agent Skills](https://agentskills.io) format as published, so
  a `SKILL.md` you wrote for Claude Code, Codex, or Cursor works here unchanged
  (and vice versa). Found in `<project>/skills/`, `~/.claude/skills/`,
  `~/.worksmith/skills/`, and the project-local versions of both, nearest
  winning. Only each skill's one-line description sits in the prompt; the model
  calls the `skill` tool to load the rest, and reads `references/` itself.
  `/skill` opens the catalog in the TUI with `[active]` and `[catalog]` markers.
  The left pane filters names/descriptions; the right previews instructions.
  Press Tab to switch panes, arrows or `j/k` to move/scroll, `gg`/`G` for
  top/bottom, `/` to filter, Enter to load, `u` to unload, and Esc to leave filter editing (preserving results), then Esc again to close.
  Narrow terminals stack the panes. Browsing never loads instructions.
  `/skill <name>` loads and `/skill unload <name>` unloads in both frontends;
  plain `/skill` lists the catalog. Changes apply to the next model request,
  including the next step of a running turn; they cannot change an in-flight
  request or erase past tool results. Loaded previews show the pinned snapshot;
  unload and reload to pick up file edits. Workers inherit independent snapshots.
  `[catalog]` means automatically discovered; `[active]` means full instructions
  are pinned. Fresh processes start with the catalog; the model can activate skills
  on demand. There is no separate byte/count cap on skills; all active instructions
  consume model context and remain until explicitly unloaded. The browser uses a
  dedicated screen with word-wrapped preview, controls, and status text.
  See [prompt and cache behavior](docs/content/guide/prompt-cache.md).
- **Typed event stream** → `--mode json` and JSONL session files.
- **Sessions** under `~/.worksmith/sessions/` with `--resume`/`--continue`.
  `WORKSMITH_HOME` relocates the whole global directory (config, sessions,
  global memory), which is useful for throwaway runs and used by the test suite.
  A relocated home starts with no config. Hosted first runs can still use
  `--model openrouter/...` or `--model openai/...` when the matching API key env
  var is set; local/custom providers still need a provider section because
  Worksmith cannot guess their URL.
- **Config** (`~/.worksmith/config.toml` + project override) and `AGENTS.md` /
  `CLAUDE.md` discovery.
- **Memory** (global + project SQLite, supersede semantics): FTS5 search ranked
  by text match, exact-subject hit, importance, recency, and a project boost.
  The agent reaches it through the `memory` tool (`search` / `remember`), with
  write-time dedup so restatements don't grow the store. Workers *propose*
  rather than write, and `/memory pending` and `/memory approve <id|all>` review
  them. If a proposal corrects an existing memory, `/memory supersede <new> <old>`
  accepts the proposal and marks the old row superseded instead of keeping both
  active. Ids accept any unique prefix (git-style) and Tab completes them.
  `/memory extract` distills the current session into at most a few candidates
  using a classifier biased toward saving nothing.
- **Memory mining** (`/memory mine [n]`): reads *past* sessions of the current
  project and files what they taught as proposals. Asking a small model to
  volunteer memories mid-turn does not work. Across 1021 recorded sessions the
  `memory` tool was called seven times, every one of them a search. So the
  archive is read afterwards instead, newest first, skipping sessions already
  mined and ones too slight to be worth a model call. Everything lands in
  `/memory pending`, scoped to the project the session ran in. A lesson from one
  repo is not a global fact.
- **Knowledge** (`.worksmith/knowledge.db`): the project's own docs and source,
  chunked on paragraph boundaries and FTS5-indexed, searched via the `knowledge`
  tool or `/knowledge search`. The index maintains itself. A search indexes on
  demand and re-checks the tree at most once a minute, so the first query works
  with no setup, and `/knowledge index` forces a rebuild. It is rebuildable by
  design and never injected into the prompt wholesale. Memory is what was
  decided; knowledge is what the repo says.

## The validation loop

With `--until "<command>"` (or `agent.validate` in config, or `/validate <cmd>`
in the REPL), a turn is not done when the model stops talking. It is done when
the command exits 0. On failure, the command's output is fed back as a re-plan
directive and the model tries again, bounded by `agent.max-retries`. The loop
also spots the model repeating identical tool calls, nudges it, then escalates.
That is what keeps weaker models on task.

## TUI

The default interactive mode is a full-screen ratatui interface that renders
four visually distinct channels: **you**, the **assistant**, **tool** activity,
and the model's **thinking**. The footer shows the model, context %, and token
counts, including `↻` for reasoning tokens as they stream and `⚠cut` when the
last completion was truncated rather than finished.

Edits from `edit`/`write` render as colored unified diffs so you can see exactly
what changed.

**Images.** Mention one with `@`, like a file: `@~/Desktop/shot.png what's wrong
with this layout?`. PNG, JPEG, GIF, WebP, BMP, TIFF, and HEIC (converted with
`sips` on macOS). The `read` tool does the same when the model opens an image.
Each one is shrunk to about 2,000 tokens by area, not by its longest side,
because a phone screenshot capped at 1,024 tall came out 471 wide and the
model could not read it. The three most recent go with each request; older
ones become a one-line note. The model needs `vision = true` in its
`[models.*]` block.

The composer is multi-line and paste-safe (bracketed paste drops a whole
snippet in at the cursor instead of sending it line-by-line), with input
history. Typing while a turn is running steers the model at its next step.

Keys: `Enter` sends, or steers a running turn · `Ctrl+N` inserts a newline
(`Alt`/`Shift+Enter` too when the terminal reports it) · `Ctrl+G` edits in
`$EDITOR` · `↑`/`↓` browse input history · `←`/`→`/`Home`/`End` move the cursor
· `Ctrl+W` deletes a word · `Tab` completes commands, ids, models, and `@path`
mentions · `Esc` aborts a running turn, clears input, or enters normal mode from
an empty composer · `Ctrl+C` quits · `Ctrl+O` expands/collapses long tool output
and diffs · `Ctrl+T` shows/hides thinking.

Normal mode (`Esc` on an empty composer, or `jj` when configured) is for reading
the transcript: `j`/`k`, arrows, `PageUp`/`PageDown`, `Ctrl+U`/`Ctrl+D`,
`g`/`G`, `/` search, `n`/`N` next/previous match, `y` copy what is under the
cursor (the command, the code block, or else the message), `Y` copy the whole
entry, and `i`/`Enter`/`Esc` returns to typing. `/copy` copies a code block
from the last reply without leaving the composer: `/copy 2` for the second.
Copying works over SSH (OSC 52) and falls back to `pbcopy` in Terminal.app,
which ignores OSC 52. The mouse wheel scrolls the
transcript by default; `/mouse off` gives the wheel back to the terminal for
selection.

Commands: `/help`, `/new`, `/compact`, `/metrics [session-id]`, `/stats [session-id]`, `/validate
<cmd|off>`, `/fast`, `/think`, `/route`, `/model`, `/pair`, `/review`, `/copy`, `/memory`,
`/knowledge`, `/skill`, `/spawn`, `/agents`, `/trust`, `/mouse`, `/history`, and
`/quit`. `@path` includes a file in your message.

## Plain REPL commands (`--plain`)

The line REPL keeps the core command set, but it does not have the full TUI
event loop. Use the TUI for overlays, live metrics, model switching, routing,
normal mode, mouse mode, pairing toggles, and trust prompts.

```
/help                     show commands
/quit                     exit
/new                      start a new session
/compact                  summarize the session now
/stats [session-id]       show usage, costs, and workers (/metrics also works)
/memory [list|global|project|show <id>|forget <id>|add <scope> <kind> <subject> <content...>]
/memory search <query> | /memory extract | /memory mine [n]
/memory pending | /memory approve <id|all> | /memory supersede <new> <old>
/knowledge [index|search <query>|status]
/skill [name | unload <name>]
/spawn [-n N | --each-files <regex>] <task>
/agents [list|show <id>|kill <id>|nudge <id> <msg>|drop-queued]
/validate <cmd|off>       success check for a turn
@path                     include a file's contents in your message
```

Two differences from the TUI, both from having no event loop at the prompt:
a `/spawn` that needs the planner blocks until it returns, and worker results
are reported (and added to the session) at the next prompt rather than the
moment they finish, with no automatic synthesis turn.

Ctrl+C aborts the current turn; Ctrl+D exits.

## Development

```sh
cargo test        # unit + streaming/tool-call integration tests
cargo clippy
```

Tests point `WORKSMITH_HOME` at a per-process scratch directory
(`tests/common/mod.rs`), so a run never touches your real sessions or memory.

### Cutting a release

1. Bump `version` in `Cargo.toml` and `Cargo.lock`, run `cargo test` and
   `cargo clippy --all-targets -- -D warnings`, commit, then tag `v<version>`.
2. Push `main` and the tag. The release workflow builds the macOS arm64 and
   Linux x86_64 (musl static) binaries and attaches them to the GitHub release.
3. Update the Homebrew tap
   (`bradleyd/homebrew-worksmith` → `Formula/worksmith.rb`) after the release
   artifact exists. Point it at the new macOS tarball and fill `sha256` from
   that artifact. Users then get it with `brew upgrade`.
