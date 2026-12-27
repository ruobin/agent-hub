# Claude adapter: what we know

**Built 2026-12-27,** in `src/claude/`. Checked with `claude` 2.1.358 and Haiku.

```
hub new --provider claude [--model haiku] [--read-only | --full-access]
```

## How the adapter works

- **One `claude` process per thread.** It closes when idle, by SIGTERM, and resumes on the next prompt.
- **It loads the user's normal settings,** hooks, plugins and MCP servers. This includes a project's own
  `.claude` folder, whose hooks can run commands. `claude -p` shows no trust question, so **only open
  threads in folders you trust.**
- **Access:**

  | Thread | Claude's mode | What it means |
  |---|---|---|
  | `--read-only` | `default`, plus "ask" rules | Asks before every command, edit and MCP call, even harmless ones like `ls`. "Ask" beats the user's own "allow" rules |
  | normal | `acceptEdits` | Edits in the folder are free. The user's "allow" and "deny" rules apply, so a general "allow" for `Edit` may cover other folders too |
  | `--full-access` | `bypassPermissions` | Never asks |

- **"Yes for the session" stays in the session.** Claude suggests saving the rule in the user's settings
  and switching to a laxer mode. We take only the rule. In a read-only thread it has no lasting effect.
- **Background work is off,** as are `Monitor`, `ScheduleWakeup` and scheduled jobs. Claude starts a turn
  by itself when such work ends, which would break "one prompt, one turn". Claude runs the command
  normally instead.
- **`AskUserQuestion` is off,** because we have no form for it yet. Claude asks in plain text.
- **Subagents' own messages are not shown.** Their approvals are, and each subagent is one line, with its end. Those
  that a subagent starts are only on the [map](gui.md#the-map); `parent_tool_use_id` tells whose they are.
- **Processes are noted often,** because Claude announces a command some time before starting it: after
  0.3 seconds, then every second for 10 seconds, then every 10 seconds. This starts afresh with every tool
  call and approval. Codex now gets the same.

## Results with real Claude

| Check | Result |
|---|---|
| Daemon or Claude killed at 11 moments (`live_step2.py claude`) | 11 of 11: no command ran twice, nothing was left running |
| Approvals, stop, idle, resume, transcript (`live_claude.py`) | 14 of 14 |
| Stop a command | 0.06–0.09 s |
| Answer after an idle close | 2.1–3.7 s |
| Memory per open thread | 64 MB for Claude, plus about 220 MB for this user's MCP servers |

After a daemon crash, a Claude thread took 3 to 7 seconds to settle, because its MCP servers are slow to
stop.

## Experiments before building

Scripts: `c1_approve_stop.py`, `c2_endings.py`, `c4_gaps.py`, `c5_settings.py` and `c6_edges.py` in
`experiments/`. Except for one trial in C5, these ran without the user's settings and MCP servers.

## Verdict

We can drive the `claude` program directly. We need neither Anthropic's SDK nor an MCP server of our own.

The risk is that this protocol is described only by the SDK's type definitions, not in `claude --help`. So
it may change without notice, and our tests should record which version they were checked with.

## Connection

One process per thread, exchanging one JSON object per line:

```
claude -p --input-format stream-json --output-format stream-json --verbose
       --include-partial-messages --replay-user-messages --permission-prompt-tool stdio
       --session-id <uuid> | --resume <uuid> | --session-id <uuid> --resume <other> --fork-session
```

| Need | How | Result |
|---|---|---|
| Approval | It sends `control_request` / `can_use_tool`; we answer `allow` or `deny` | Both work; nothing runs before the answer |
| Our turn ID | `uuid` on the user message | Echoed back, and saved in the transcript |
| Item IDs | Message ID and block, tool use ID | The same live and saved |
| Stop | `control_request` / `interrupt` | Command gone in 0.02 s; the process takes the next prompt |
| Resume | `--resume` | Remembered; answered in 1.1 s |
| Prompt while a turn runs | Another user message | Echoed when Claude takes it up, after the running tool. If the turn ends first, it starts the next turn by itself |
| Copy a conversation | `--resume <uuid> --fork-session --session-id <new uuid>` | Works while the first runs, and from another folder |
| Models | In the answer to `initialize` | Those of the account, older ones marked `overflow` |
| Another model | `control_request` / `set_model`; effort with `apply_flag_settings` | At once, in the same process. An unknown model is refused |
| Plan usage | `control_request` / `get_usage`, not documented | Answered in about 3 s, without a prompt |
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

## Importing sessions

We read the same transcripts, also those of the terminal and the Claude app.

- **What is a prompt.** Many lines of type `user` are not: tool results, notes from Claude Code, summaries, and what a
  finished background task reports. Slash commands and `!` commands count as prompts.
- **Scripted sessions** have an `entrypoint` that starts with `sdk`. That includes threads made by agent-hub.
- **Titles** come from `custom-title` or `ai-title` lines, or else the first prompt.
- **The folder** is the first `cwd` in the file, since Claude looks for a session by where it began.
- **Nested subagents** are not in the transcript, but in `<session>/subagents/*.meta.json`.
- 455 files (1.1 GB) were listed in about 1.3 s, and the largest (120 MB) was imported in 0.3 s.

## Not tested

- Long threads, images, and running out of the plan's limit
- Whether a hook that approves things can get past the "ask" rules of a read-only thread
- A folder with its own `.claude` settings
