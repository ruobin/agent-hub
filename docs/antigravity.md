# Antigravity

agent-hub runs `agy acp`, Google's own server for the Agent Client Protocol (ACP, version 1). There is one
process per thread. Checked with `agy` 1.6.4 on 2026-12-27.

```bash
hub new --cwd ~/some/project --provider antigravity --model gemini-4-neon-low
```

`--model` takes a name from `agy models`, or the model alone with `--effort`. An unknown name fails at once.

**Google's terms allow this.** [Section 6](https://antigravity.google/terms) permits running the unmodified
Antigravity through its supported interfaces, including ACP and as a subagent of another tool. We never touch
its credentials. A reply on Google's forum says otherwise about `agy -p` behind MCP, but it cites an FAQ entry
that no longer exists.

## Access

| Thread | How it runs | What asks |
|---|---|---|
| `--read-only` | Mode `default`, with settings of its own | Every edit and command |
| Default | Mode `accept-edits`, with your settings | Commands, unless your own rules allow them |
| `--full-access` | `--dangerously-skip-permissions` | Nothing |

- **Your "always allow" rules count in default threads.** They can allow much more than reading: a rule for `gh`
  or for an `ssh` command lets the agent run it without asking. Look at `permissions` in
  `~/.gemini/antigravity-cli/settings.json`.
- **They do not count in read-only threads.** `default` mode alone would still obey them, so these threads use
  `~/.agent-hub/antigravity` for settings and history (`--gemini-dir`). You stay signed in. Your global
  skills, rules and MCP servers are missing there.
- There is no sandbox. Antigravity's `--sandbox` made no difference to what it asked, so we do not use it.
- Antigravity offers only "allow once", so `hub approve --session` means once.

## After a crash

- **Finding a prompt.** The history has no message IDs. So we attach a link, `agent-hub:turn/<ID>`, to every
  prompt. It comes back in the history, and the agent sees it too.
- **Reading the history** needs Antigravity itself, so we start one for a moment and use `session/load`.
- **How a turn ended is not in the history.** A turn whose end we did not see becomes `interrupted`, even if it
  finished in the very last moment. Its text is kept.
- When the daemon dies, Antigravity stops its command and exits within 0.2 seconds. When Antigravity itself is
  killed, its commands go on, and we stop them.
- A prompt reaches the history between 0.3 and 0.8 seconds after it is sent, before any tool runs.

## Importing sessions

- **One folder at a time.** `session/list` without a folder gave no answer within 40 seconds, with about 9,000
  conversations. With a folder it took about 5.
- `session/load` replays a session without times or how its turns ended. So every turn gets the session's last time, and
  counts as completed.
- **Not twice.** Its turns have no IDs, so we cannot tell which are new.
- **Not read-only.** Those threads have a history of their own, without your sessions.

## Other findings

- Closing a session leaves its MCP server running. That is why threads do not share a process.
- **A tool call may take 3 minutes.** So `thread_wait` returns after 2.5 minutes at most, and the agent calls it
  again.
- It asks before each MCP call. We answer for our own three tools.
- A turn ends only when its background commands have.
- **A second `session/prompt` during a turn** joins the work. The first request is answered at once with `end_turn`,
  and the second one when all is done.
- `session/fork` copies a session that is at work, also from another process and into another folder.
- `session/set_model` and the options `model` and `thought_level` work between turns. `agy models` lists each model
  once for each effort. We show it once, with a menu for the effort.
- `agy usage --json` tells how much of the plan is used, in about 5 seconds.
- One process takes about 245 MB. Opening a thread again took about 5 seconds, answer included.

## Checked

`experiments/live_antigravity.py` (16 of 16) and `live_step2.py antigravity` (11 of 11). The findings come from
`a1_handshake.py` to `a6_long_call.py`, `g1_send_now.py`, `g2_fork.py` and `g3_models.py`.

Not tested: long threads, reaching a plan's limit, hooks, and other ACP agents. The code in
`src/acp` is general except for the program's flags and how it reports commands and MCP tools.
