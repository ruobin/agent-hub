# Claude adapter: what we know

**Not built yet.** These are results from experiments with `claude` 2.1.358 and Haiku on 2026-12-27, with
the user's settings, hooks and MCP servers turned off. Scripts: `c1_approve_stop.py`, `c2_endings.py` and
`c4_gaps.py` in `experiments/`.

## Verdict

We can drive the `claude` program directly. We need neither Anthropic's SDK nor an MCP server of our own.

The risk is that this protocol is described only by the SDK's type definitions, not in `claude --help`. So
it may change without notice, and our tests should record which version they were checked with.

## Connection

One process per thread, exchanging one JSON object per line:

```
claude -p --input-format stream-json --output-format stream-json --verbose
       --include-partial-messages --replay-user-messages --permission-prompt-tool stdio
       --session-id <uuid> | --resume <uuid>
```

| Need | How | Result |
|---|---|---|
| Approval | It sends `control_request` / `can_use_tool`; we answer `allow` or `deny` | Both work; nothing runs before the answer |
| Our turn ID | `uuid` on the user message | Echoed back, and saved in the transcript |
| Item IDs | Message ID and block, tool use ID | The same live and saved |
| Stop | `control_request` / `interrupt` | Command gone in 0.02 s; the process takes the next prompt |
| Resume | `--resume` | Remembered; answered in 1.1 s |
| Memory | | 42 MB at start, 48 MB after 3 short turns |

## Differences from Codex

- **Closing stdin does not stop the work.** Claude finishes the turn first, commands included. If a
  background command is running, it stays open: more than 20 seconds in our test.
- **SIGTERM is the way to end it.** It exited in 0.9 s and took its commands along, background ones too.
- **SIGKILL leaves commands running,** as with Codex, so we must record processes here too.
- **Interrupt leaves background commands running.** `stop_task` ends them; `task_started` gives the ID.
- **An open approval fails when stdin closes.** Claude is told no, may try another way, and then finishes.

## After a crash

The transcript is `~/.claude/projects/<folder>/<session>.jsonl`. We can read it without starting Claude.

We killed Claude at 11 moments from 0 to 3 seconds after sending, twice each:

| Killed after | Prompt saved | Command had run |
|---|---|---|
| 0–0.1 s (8 trials) | 0 of 8 | 0 of 8 |
| 0.2–3 s (14 trials) | 14 of 14 | 1 of 14 |

So the Codex rule holds here: if the prompt is absent and the process is gone, sending it again is safe. As
with Codex, this is evidence and not proof.

A resumed session did not continue the interrupted turn by itself.

If only the daemon dies, Claude carries on alone until the turn ends. After a restart we either find a
completed turn to import or stop what is still running.

## Not tested

- The user's own settings, hooks and MCP servers, which will add memory and start time
- Long threads, subagents, images, and `AskUserQuestion`
- Whether a permission rule in the user's settings can approve something before we are asked
