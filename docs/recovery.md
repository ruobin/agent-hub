# Crash recovery

> **Not built yet, apart from sending a prompt and Stop.** For now, a turn that was `starting` or
> `running` when the daemon or Codex died becomes `needs_review`.

## Promises

1. Once a command is acknowledged, it is on disk. This covers a daemon crash. After a power
   cut, the last moments before it can be lost.
2. A prompt is sent again only when the agent has no record of it and its process is gone.
3. When we cannot tell what happened, we say so and ask. We never guess.

We cannot promise that an interrupted turn has no side effects. An agent may already have
edited files or run commands.

## Turn states

```
queued ──> starting ──> running ──> completed | failed | interrupted
              │            │
              └────────────┴──(crash, outcome unclear)──> needs_review
```

`needs_review` offers two choices: **send again** or **mark as stopped**.

## Sending a prompt

1. Save the turn as `queued` and acknowledge the client.
2. When the agent is ready, mark the turn `starting` and commit.
3. Send `turn/start` with the turn's ID as `clientUserMessageId`.
4. When Codex names the turn, save its ID and mark ours `running`.

Step 2 matters most. A turn still marked `queued` was certainly never sent.

## After a daemon crash

On startup, before accepting commands:

1. Take the single-instance lock. If another daemon holds it, exit.
2. Wait for leftover agents listed in `agent_process` to exit, then stop any that remain. Codex
   normally exits by itself within a second of the daemon dying. Signal a process group only if the PID
   **and start time** both match, because the system reuses PIDs.
3. Mark open approvals as expired. The request died with the process.
4. Settle each unfinished turn using the table below.

| What we find | What we do |
|---|---|
| `queued` | Send it. It never left |
| Our turn ID, turn completed | Import the missing items, mark `completed` |
| Our turn ID, turn failed | Import the missing items, mark `failed` |
| Our turn ID, turn unfinished or interrupted | Import what exists, mark `interrupted`, offer Continue |
| Message ID absent, and the old process is confirmed gone | Send it again |
| Message ID absent, but the old process may still be running | `needs_review` |
| Codex's history cannot be read | `needs_review` |

To look, we start Codex, call `thread/read` with `includeTurns`, and search for a
`userMessage` whose `clientId` is our turn ID.

**Why resending is safe enough.** In [experiment E2](plan.md#results), no command ever ran while the
message was missing, in 21 such cases. The owner agreed to this on 2026-12-27. It is evidence, not
proof, so run E2 again when Codex changes.

An interrupted turn never continues by itself. That avoids a loop where a turn that crashes
the daemon is restarted forever.

## After an agent crash

If only the Codex process dies, the daemon settles that thread the same way. Other threads
are unaffected. The session restarts when the next prompt arrives, not in a loop.

## Stop

1. Send `turn/interrupt` and wait up to 10 seconds for `turn/completed`.
2. Send `thread/backgroundTerminals/clean`. Without it, the running command **keeps going**
   after the turn has ended. This also stops anything the thread left running on purpose, such
   as a dev server.
3. If either step gets no answer, send SIGTERM to Codex's process group.
4. If Codex is still alive after 3 seconds, list its descendants, then SIGKILL Codex and each of
   them. Commands have their own process groups, so killing Codex's group alone misses them.
5. Mark the turn `interrupted`.

For a normal shutdown, close Codex's stdin. It saves its history and stops its commands.

## Crash points to test

The tests kill the daemon with SIGKILL at each point, restart it, and check the result.

| # | Killed | Expected |
|---|---|---|
| C1 | Before the first commit | No turn exists; the client's retry creates exactly one |
| C2 | While `queued` | Sent once |
| C3 | After `starting` is saved, before the write | Sent once |
| C4 | After the write, before Codex confirms | Found by turn ID, or sent again |
| C5 | While text is streaming | `interrupted`; saved text is intact |
| C6 | While an approval is open | Approval expired, turn `interrupted` |
| C7 | After Codex finishes, before we save it | `completed`, with nothing missing |

In C3 and C4 the prompt may be sent a second time, but no command may ever run twice. In every other
case the fake agent must receive the prompt no more than once.
