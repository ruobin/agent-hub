# Design

## Goal

Run several coding agents at once on one Mac, with low memory use, and never lose
or silently repeat work after a crash.

**In the first version:** Codex threads, streaming output, approvals, stop, resume,
crash recovery, and a command-line client.

**Added since:** Claude, Antigravity through ACP, Git worktrees, delegation, [a Mac window](gui.md), and importing
sessions.

**Later:** other ACP agents.

**Not planned:** mobile apps, a relay for remote access, pull request tools, a browser
UI, Windows. Leaving these out is what keeps the project small.

## Why not port T3 Code

At commit `fc6022c7982` (2026-12-27) its server is about 483k lines of non-test
TypeScript, and the server and shared packages had about 11,000 commits in 90 days.

What we learned from it:

| T3 problem | Evidence | What we do |
|---|---|---|
| High memory use | 670 MB footprint 13 minutes after launch, on the owner's Mac | Native process, bounded queues, history stays on disk |
| Freezes | 20 logged on that Mac, with little CPU use and heavy paging; the Mac was low on memory | Same as above. Rust alone does not fix a full swap |
| Huge databases | [40 GB, about 2 TB written a month](https://github.com/pingdotgg/t3code/issues/44317), reported by one user | Append text, never rewrite snapshots; keep command output out of SQLite |
| Git process storms | [About 2,500 in 5 minutes](https://github.com/pingdotgg/t3code/issues/54665) | No background Git work in the first version |
| Slow first turn after idle | [20–60 s with Codex](https://github.com/pingdotgg/t3code/issues/42123) after a 2-minute release | Keep idle agents for 5 minutes, configurable |

Only the first row is mainly about the language. The rest are design choices.

## Shape

```
hub (CLI), window ──WebSocket, 127.0.0.1──> hub daemon
                                     ├─ API: commands in, events out
                                     ├─ thread actor (one per active thread)
                                     ├─ store: one SQLite writer thread
                                     ├─ session (one per active thread)
                                     ├─ codex app-server, one process shared by all Codex sessions
                                     ├─ claude, one process per Claude session
                                     └─ agy acp, one process per Antigravity session
```

One crate and one binary, `hub`. `hub daemon` runs the server; the other subcommands
are clients. The window is a crate of its own, in `app/`.

- **Thread actor.** The only task that changes a thread. It handles commands and agent
  events one at a time, so a thread needs no locks.
- **Store.** One OS thread owns the only SQLite connection, for reads too. That keeps a snapshot
  and the events after it in exact order. Add a read connection only if measurements call for it.
- **Session.** One thread's use of the agent process.
- **Server** (`src/codex/server.rs`). Owns the process, passes each message to its thread, and records
  what is running. Separate tasks read stdout, write stdin and drain stderr.
- **Adapter.** Translates one provider's protocol. `src/providers.rs` picks the adapter, and
  nothing else in the core checks a provider's name.

## Words

| Word | Meaning |
|---|---|
| Thread | One conversation, tied to a provider and a folder |
| Turn | One prompt and everything the agent does until it stops |
| Item | One piece of a turn: a message, reasoning, a command, a file change, a prompt that the user added |
| Session | A thread open at a live agent process |

## Adapter interface

The core sends an adapter commands (start a turn, add to it, interrupt, answer, shut down) and receives events
(text, items, approvals, turn ended, exited). Both are plain channels; see `src/agent.rs`.

An adapter must also answer one question after a restart: "did you receive this prompt?" Recovery depends on it. See [recovery.md](recovery.md).

Claude and Antigravity fitted this without changing the commands or events. A new adapter needs `spawn`, which also copies a
conversation if the thread has `forked_from`, and `find_prompt`. To import from it, it also needs `sessions` and `session`
(`src/sessions.rs`), `usage` to show its plan (`src/usage.rs`), and `models` to choose from. `src/child.rs` runs its process and keeps track of what that starts.

## Storage

Everything lives in `~/.agent-hub`, readable only by the owner. SQLite runs in WAL mode.

| Table | Holds |
|---|---|
| `thread` | Folder, model, access, native thread ID, the turn that delegated it, the thread it was copied from |
| `turn` | Prompt, status, native turn ID |
| `item` | Type, status, final text, name of its output file, times, the subagent that started it |
| `item_chunk` | Streaming text not yet folded into its item |
| `approval` | The question, its status, the answer |
| `agent_process` | PID and start time of the agent process and what it started |

**A turn's ID is also its message ID** at the agent. Sending a prompt again creates a new turn.

**Clients choose the IDs** of threads and turns. Repeating a request with the same turn ID returns the
first turn, so a client can retry safely.

**There is no event log.** A client gets a snapshot, then every later change. If it disconnects or
falls behind, it takes a new snapshot.

**Text is appended.** Clients get it every 100 ms, and it is saved within 2 seconds, or sooner if anything else is
saved or read. So a daemon crash can lose up to 2 seconds of an unfinished message, unless Codex kept it. When an
item completes, one transaction saves the final text and deletes its chunks.

**Command output goes to files,** capped at 8 MB per command: we keep the first 1 MB and the
last 7 MB. SQLite stores only the path and size.

**Intent is saved before action.** A prompt is saved as `queued`, and marked `starting` in its own
transaction before it is sent. So `queued` always means "never sent".

## Limits

Every queue is bounded.

- **Agent faster than disk:** we stop reading its stdout, the pipe fills, and it waits. All threads
  wait together, since they share the pipe.
- **Client too slow:** we drop its subscription and tell it to reload. It never slows an agent.
- **Oversized line:** a protocol line over 512 MB ends the process with an error.

## Security

- Listen on `127.0.0.1` only. Clients need a random token from a file only the owner can read.
- Reject WebSocket requests that carry a browser `Origin`, so a web page cannot connect.
- By default Codex can write only inside the thread's folder and asks before going further.
- Claude and Antigravity have no sandbox. The user's own "allow" rules apply, except in read-only threads. A project's
  own agent settings are loaded too, so only open threads in trusted folders.
  Full access is an explicit choice per thread.
- An agent that may run any command can also run `hub`, and so answer approvals or start threads. Codex's
  sandbox and the others' questions guard against that; `--full-access` does not.
- Never log prompts, output or credentials at the default level. Logins stay with each
  provider's own CLI.

## Libraries

`tokio`, `serde`, `serde_json`, `rusqlite` (bundled SQLite), `axum`, `tokio-tungstenite`, `clap`,
`anyhow`, `tracing`, `uuid`, `nix`.

## One process for all threads

All threads share one Codex process. It starts when the first thread needs it and closes when the last
one lets go. We first gave each thread its own, which cost 108–128 MB each. Ten threads in one process
use about 350 MB in total ([results](plan.md#results-2026-12-27)).

A thread lets go after 5 idle minutes. We stop its commands and send `thread/unsubscribe`, so Codex can
unload it. In experiment E7, unloading four of five threads freed about 110 MB, and an unloaded thread
could be resumed at once.

**The cost is isolation.** If Codex dies, every running turn is cut off, and each is settled as in
[recovery.md](recovery.md). We also end Codex ourselves, for everyone, if a turn will not stop within 10
seconds.

**Subagents.** Their approvals go to the thread that started them, found through `parentThreadId`. This is
tested only with the pretend Codex, because the real one did not start a subagent when asked.

**Long threads resume in about a second.** By default Codex answers a resume with the whole history: up to
124 MB for the owner's longest threads. We set `excludeTurns`, since we have our own copy. Measured on
copies, without a login or MCP servers (`experiments/e8_long_resume.py`):

| Saved thread (compressed) | Resume | Default answer | Codex memory after |
|---|---|---|---|
| 17 MB | 0.45 s | 8 MB | 165 MB |
| 30 MB | 0.04 s | 30 MB | 46 MB |
| 121 MB | 0.12 s | 124 MB | 73 MB |
| 132 MB | 0.98 s | 77 MB | 359 MB |

Each was measured once. The model's own time to read a long thread comes on top.
[T3 users saw 20–60 seconds](https://github.com/pingdotgg/t3code/issues/42123) in all.
