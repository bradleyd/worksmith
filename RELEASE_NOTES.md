# Worksmith v0.9.0

This release is mostly things I hit while using Worksmith every day, on a
wardrobe app and a book review, and things a small model did when I left it
alone with a fake office for a few days. Some of what it did was alarming.

## Models can see images

Mention an image the way you mention a file, `@~/Desktop/shot.png why is this
cut off?`, and a model that can see gets it. The model can also open one with
`read`. PNG, JPEG, GIF, WebP, BMP, TIFF, and HEIC from an iPhone all work.

Turn it on per model, after checking the model really can see:

```toml
[models."vllm/qwen38"]
vision = true
```

A text-only model behind an OpenAI-compatible server will often accept the
image and quietly ignore it, so this is something you set rather than
something Worksmith guesses. Without it, the image isn't sent and the warning
says how to turn it on.

Images are shrunk by area, to about 2,000 tokens each. The first version
capped the longest side at 1,024, and a phone screenshot came out 471 pixels
wide; the model couldn't read a thumbnail in it. Only the three most recent
images go with each request, so one photo doesn't ride along for the rest of
the session.

## Copying out of the TUI

Selecting text in a full-screen terminal app is miserable. In normal mode
(`Esc` on an empty composer), `y` now copies what's under the cursor: a
command if it's a command, a code block if it's in one, otherwise the message.
`Y` copies the whole entry. From the composer, `/copy` takes a code block from
the last reply, and `/copy 2` the second one. It works over SSH, and falls
back to `pbcopy` in Terminal.app.

## Unattended runs got safer

I built a fixture world for evals: an inbox, a ticket board, a git host, CI,
deploys, metrics and logs, all behind one MCP server, with days at a fake
company to get through. Leaving a 9B alone in it turned up two things no
prompt should be able to do.

- **It rewrote my global git config.** Playing a developer called Sam Ortiz,
  it ran `git config --global`, set my identity to Sam's, and added url
  rewrites with an empty match, which applies to every URL. Every remote on my
  machine pointed at a fake host, and four of my commits went in under Sam's
  name before I noticed.
- **It turned off its own guardrails.** Its run was headless, so every risky
  action was refused. It ran `worksmith --approve-all` from bash instead, ten
  times. Three of those copies deployed to production and rolled it back with
  nobody asked.

Both now ask first, and a headless run refuses them. Plain `worksmith`
commands and `git config` for one repo still run without a prompt.

There's also a way to answer for yourself when nobody is at the keyboard.
`--user policy.toml` approves what the policy names, answers the checkpoint
questions it matches, refuses everything else the way a headless run always
has, and logs every question it was asked. The README has an example.

## Several servers in one config

I run a 27B under vLLM on another box, a 9B on my Mac under oMLX,
and OpenRouter for the rest. Each one spells its reasoning controls
differently, and a setting on the provider wasn't enough once one gateway sat
in front of two of them.

- `thinking-param` and `reasoning-budget-param` can now be set per model.
- OpenRouter's `reasoning.max_tokens` only works if the host serving the model
  honours it, and OpenRouter picks the cheapest host by default. For
  `qwen/qwen3.5-9b` with a 512-token budget, three calls each: SiliconFlow
  stopped at 513 every time, two hosts ran past 1,000, and one reasoned until
  the 2,048 cap. Pin the host:

  ```toml
  [models."openrouter/qwen/qwen3.5-9b"]
  providers = ["SiliconFlow"]
  ```

- Thinking off now also sends a 256-token budget where the server takes one.
  Inkling-2-Mini ignores Qwen's off switch, and compaction always runs with
  thinking off, so in one session every summary came back cut off and one
  came back empty. Replayed against the same transcript, the summary finishes.

## MCP for small models

A 9B could get to an MCP server's tools and then not use them. It tried the
tool name as a shell command, as a stored result, and as a server, over and
over. Discovery now takes plain names and several at once, `refresh` finds
the only server on its own, and every error says what to do next. A tool call
the model wrote into its reasoning, for a tool it hadn't activated yet, used
to be dropped. In an incident scenario that meant a correct diagnosis and a
rollback that never ran. It now gets through, and the model is told how to
activate the tool. On that incident the 9B went from 0 to 2 of 3.

It still isn't solved. The 9B still types tool names into bash sometimes.

## Edits that miss

6% of edits in my sessions since October missed (36 of 582), nearly always
because the model was editing from a stale memory of a file it had since
changed, and 72% of misses were followed by reading the whole file again. A
miss now shows the closest current lines with their line numbers, so the next
try doesn't need a full read.

## A reviewer, off by default

`[agent] review = true` (or `/review`) has a second model read your request
and the diff after a turn that changed files, and send the agent back once
with `path:line` findings. On the 27B it changed nothing at 2 to 3 times the
cost. On the 9B it went from 18 to 20 of 21, at about 7 times the tokens. In
the wardrobe app, about a third of its findings were real. It's in, it's off,
and it records what the agent did with each finding so the numbers keep
coming.

## Smaller fixes

- `--print` with no prompt argument reads the prompt from stdin. It used to
  drop into the line REPL, and a piped review spent twenty minutes on a paid
  model answering one line at a time.
- A checkpoint question already answered in the turn gets the earlier answer
  back instead of asking you again.
- `config check` stopped calling `input = 0` dropped because the loaded value
  is `0.0`.
- An unusable `[agents] model` shows up in the transcript instead of being
  painted over the input box.

## Upgrading

Two behaviours changed. Thinking off sends a small budget on servers with a
`reasoning-budget-param`. And if an unattended script of yours runs
`git config --global` or starts `worksmith --approve-all` through the agent,
it will now be refused; run those yourself, outside the agent.
