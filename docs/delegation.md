# Delegation

An agent can give work to another agent, go on with its own, and read the answer.

```bash
hub new --cwd ~/some/project --delegate
hub send 3f2a "Ask Codex to review my uncommitted changes, then fix what it finds"
```

It is off unless you ask for it, because every task uses your plans.

## What the agent gets

Three tools, from an MCP server that is `hub` itself (`hub mcp`, one small process per thread):

| Tool | Does |
|---|---|
| `delegate_task` | Starts a new thread with Codex, Claude or Antigravity, and returns at once |
| `thread_wait` | Waits up to 10 minutes for the answers, or 2.5 for Antigravity. It can be called again |
| `thread_read` | Shows the steps taken so far |

You allowed these three by using `--delegate`, so they never ask. What the new thread does asks as usual.

## Rules

- **Never more access than the thread that delegates.** Asking for more gives the same.
- **Own folder.** A task that may write gets [a worktree](worktrees.md) and is told to commit there. It does not
  see uncommitted changes. A `read_only` task works in the same folder, so it can review unfinished work.
- **One level.** A delegated thread cannot delegate.
- **Limits.** 4 delegated threads at once, for the whole daemon (`AGENT_HUB_MAX_DELEGATED`), and 10 per turn.
- **`hub stop` stops the thread and everything it delegated.** If a turn simply ends, its tasks go on.
- **After a crash** each thread is settled by itself, as in [recovery.md](recovery.md).

A delegated thread is an ordinary thread: `hub list`, `hub watch` and `hub send` work on it. Its agent closes
after 5 idle seconds instead of 5 minutes. Its worktree stays until you remove it.

## Approvals

Whoever watches the first thread also sees what its tasks ask for, and answers with `hub approve`. The
waiting agent cannot answer for you.

**Use Codex for reviews.** Its sandbox makes `read_only` safe without questions. The others have no sandbox, so
read-only they ask you before every command, and wait until you answer. The tool tells agents this.

## Checked

`tests/crash.rs` drives the real `hub mcp` against pretend agents. `experiments/live_delegation.py` has real
Codex and real Claude delegate to each other, review an uncommitted bug, and be stopped together.

Not tested: long tasks, reaching a plan's limit, and agents that Claude or Codex start by themselves
inside a delegated thread. Those do not count towards our limits.
