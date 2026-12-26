# Design

## Goal

Run several coding agents at once on one Mac, with low memory use, and never lose
or silently repeat work after a crash.

**In the first version:** Codex threads, streaming output, approvals, stop, resume,
crash recovery, and a command-line client.

**Later:** Claude, ACP agents, delegation between agents, Git worktrees, a GPUI app.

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
hub (CLI) ──WebSocket, 127.0.0.1──> hub daemon
                                     ├─ API: commands in, events out
                                     ├─ thread actor (one per active thread)
                                     ├─ store: one SQLite writer thread
                                     └─ session (one per active thread)
                                          └─ codex app-server, own process group
```

One crate and one binary, `hub`. `hub daemon` runs the server; the other subcommands
are clients.

- **Thread actor.** The only task that changes a thread. It handles commands and agent
  events one at a time, so a thread needs no locks.
- **Store.** One OS thread owns the only SQLite connection, for reads too. That keeps a snapshot
  and the events after it in exact order. Add a read connection only if measurements call for it.
- **Session.** Owns one agent process. Separate tasks read stdout, write stdin and drain
  stderr, so a flood of output cannot block a Stop.
- **Adapter.** Translates one provider's protocol. The core reads declared capabilities
  and never checks a provider's name.

## Words

| Word | Meaning |
|---|---|
| Thread | One conversation, tied to a provider and a folder |
| Turn | One prompt and everything the agent does until it stops |
| Item | One piece of a turn: a message, reasoning, a command, a file change |
| Session | A live agent process serving a thread |

## Adapter interface

The core sends an adapter commands (start a turn, interrupt, answer, shut down) and receives events
(text, items, approvals, turn ended, exited). Both are plain channels; see `src/agent.rs`.

Step 2 adds one question an adapter must answer after a restart: "did you receive this prompt?"
Recovery depends on it. See [recovery.md](recovery.md).

We designed this against Codex alone, so expect it to change when Claude arrives.

## Storage

Everything lives in `~/.agent-hub`, readable only by the owner. SQLite runs in WAL mode.

| Table | Holds |
|---|---|
| `thread` | Folder, model, access, native thread ID |
| `turn` | Prompt, status, native turn ID |
| `item` | Type, status, final text, name of its output file |
| `item_chunk` | Streaming text not yet folded into its item |
| `approval` | The question, its status, the answer |

Step 2 adds `agent_process`: the PID, process group and start time of each agent.

**A turn's ID is also its message ID** at the agent. Sending a prompt again creates a new turn.

**Clients choose the IDs** of threads and turns. Repeating a request with the same turn ID returns the
first turn, so a client can retry safely.

**There is no event log.** A client gets a snapshot, then every later change. If it disconnects or
falls behind, it takes a new snapshot.

**Text is appended.** Deltas are grouped and written as chunks about every 100 ms. When an
item completes, one transaction saves the final text and deletes its chunks.

**Command output goes to files,** capped at 8 MB per command: we keep the first 1 MB and the
last 7 MB. SQLite stores only the path and size.

**Intent is saved before action.** A prompt is saved as `queued`, and marked `starting` in its own
transaction before it is sent. So `queued` always means "never sent".

## Limits

Every queue is bounded.

- **Agent faster than disk:** we stop reading its stdout, the pipe fills, and it waits.
- **Client too slow:** we drop its subscription and tell it to reload. It never slows an agent.
- **Oversized line:** a protocol line over 64 MB ends the session with an error.

## Security

- Listen on `127.0.0.1` only. Clients need a random token from a file only the owner can read.
- Reject WebSocket requests that carry a browser `Origin`, so a web page cannot connect.
- By default Codex can write only inside the thread's folder and asks before going further.
  Full access is an explicit choice per thread.
- Never log prompts, output or credentials at the default level. Logins stay with each
  provider's own CLI.

## Libraries

`tokio`, `serde`, `serde_json`, `rusqlite` (bundled SQLite), `axum`, `tokio-tungstenite`, `clap`,
`anyhow`, `tracing`, `uuid`, `nix`.

## One process per thread

Each thread in use has its own Codex process, so a crash or a forced stop affects only that thread. It
costs about 100 MB each, so a process closes after 5 idle minutes. In the live check, a short thread
came back and answered in 3.6 seconds. Long threads still need checking, because
[T3 users saw 20–60 seconds](https://github.com/pingdotgg/t3code/issues/42123).
