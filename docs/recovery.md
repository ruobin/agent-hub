# Crash recovery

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

A turn in `needs_review` does not block its thread. Check the folder, then either send its prompt again
with `hub retry`, or just carry on.

## Sending a prompt

1. Save the turn as `queued` and acknowledge the client.
2. When the agent is ready, mark the turn `starting` and commit.
3. Send `turn/start` with the turn's ID as `clientUserMessageId`.
4. When Codex names the turn, save its ID and mark ours `running`.

A prompt sent into a running turn is saved as an item instead. See [gui.md](gui.md#while-an-agent-works).

Step 2 matters most. A turn still marked `queued` was certainly never sent.

## After a daemon crash

On startup:

1. Wait up to 2 seconds for the old Codex and its commands to exit, then stop any that remain. Codex
   normally exits by itself within a second. A process counts as ours only if its PID **and start time**
   both match, because the system reuses PIDs.
2. Settle each unfinished turn using the table below. Open approvals expire with the turn.

Prompts wait until step 1 is done, for every thread.

| What we find | What we do |
|---|---|
| `queued` | Send it. It never left |
| Our turn ID, turn completed | Import the missing items, mark `completed` |
| Our turn ID, turn failed | Import the missing items, mark `failed` |
| Our turn ID, turn unfinished or interrupted | Import what exists, mark `interrupted` |
| Turn ID absent, and the old processes are confirmed gone | Send it again, once |
| Turn ID absent, but the user had asked to stop it | `interrupted` |
| Turn ID absent, and anything looks odd | `needs_review` |
| Codex's history cannot be read | `needs_review` |

"Odd" means the old processes may still be running, we have items from the turn, the prompt was already
sent twice, or a thread that had earlier turns has vanished from Codex.

To look, we ask Codex for the thread's newest turn and search it for a `userMessage` whose `clientId` is
our turn ID. If it is not there, we read the full history before calling it absent. **An empty list of
turns proves nothing:** on copies of old threads, Codex listed no turns and reported no error, while the
full history had them.

**Why resending is safe enough.** In [experiment E2](plan.md#results), no command ever ran while the
message was missing, in 21 such cases. The owner agreed to this on 2026-12-27. It is evidence, not
proof, so run E2 again when Codex changes.

**Item IDs in Codex's history match the live ones,** so importing updates what we have and adds no
duplicates. If we hold more of a message than Codex saved, we keep ours.

An interrupted turn never continues by itself. That avoids a loop where a turn that crashes
the daemon is restarted forever.

### With Claude

The same table applies, with two differences:

- We read Claude's transcript file ourselves, so no Claude has to start. If the prompt is not in it and any
  line is damaged, the turn becomes `needs_review`.
- Claude does not exit when the daemon dies. It carries on, so we stop it after the same 2 seconds. A turn
  that it finished by then is imported as `completed`.

### With Antigravity

Only Antigravity can read its history, so we start one for a moment. The history does not say how a turn ended, so
a turn whose end we did not see is `interrupted`. See [antigravity.md](antigravity.md).

## After an agent crash

If only the Codex process dies, every thread with a running turn is settled the same way, at once. All
of them ask one new process. A thread that was still opening tries once more.

A killed agent leaves its commands running, and they lose the link to their parent. So we record everything
below the agent 0.3 seconds after it starts, after each new command, and after each approval. We look again
every second for 10 seconds, then every 10 seconds. When the agent dies, we also stop everything in its
process group. **A process with its own group that appears between two looks can be missed.** In 10 kills
aimed at the short shells in which Codex loads `.zshrc`, 2 outlived it, and those ended by themselves.

We watch the Codex process itself. Its output closing is not enough, because a surviving command can hold
the pipe open.

## Stop

1. Send `turn/interrupt` and wait up to 10 seconds for `turn/completed`.
2. Send `thread/backgroundTerminals/clean`. Without it, the running command **keeps going**
   after the turn has ended. This also stops anything the thread left running on purpose, such
   as a dev server.
3. If either step gets no answer, send SIGTERM to Codex's process group.
4. If Codex is still alive after 3 seconds, list its descendants, then SIGKILL Codex and each of
   them. Commands have their own process groups, so killing Codex's group alone misses them.
5. Mark the turn `interrupted`.

Steps 3 and 4 also cut off other threads' turns, because they share the process. Those are settled as
above.

For a normal shutdown, close Codex's stdin. It saves its history and stops its commands.

## Crash points to test

The tests in `tests/crash.rs` kill the daemon with SIGKILL at each point, restart it, and check the result.

| # | Killed | Expected |
|---|---|---|
| C1 | Before the first commit | No turn exists; the client's retry creates exactly one |
| C2 | While `queued` | Sent once |
| C3 | After `starting` is saved, before the write | Sent once |
| C4 | After the write, before Codex confirms | Found by turn ID, or sent again |
| C5 | While text is streaming | `interrupted`; saved text is intact |
| C6 | While an approval is open | Approval expired, turn `interrupted` |
| C7 | After Codex finishes, before we save it | `completed`, with nothing missing |

In C4 the prompt may be sent a second time, but no command may ever run twice. In every other
case the fake agent must receive the prompt no more than once.
