# Plan

Everything below is done, except other ACP agents. The comparison with T3 Code missed one target, and the owner
chose to go on.

## Experiments

Recovery rests on things we have read in the schema but not seen happen. These short checks
use the real Codex CLI and a few small prompts, which count against the owner's Codex usage.

| # | Question | If the answer is bad |
|---|---|---|
| E1 | Does `thread/read` return our `clientId` from a new process? | Match on turn ID, and use `needs_review` more often |
| E2 | If Codex is killed right after `turn/start`, is the message saved before any work begins? | A missing message stays `needs_review` |
| E3 | When the daemon is killed, does Codex exit? Do its commands? | Track and stop them ourselves |
| E4 | How much memory does each `codex app-server` use when idle? | Share one process between threads |

### Results

Run on 2026-12-27 with `codex-cli 0.180.0` and `gpt-6-luna` on macOS. The scripts are in
`experiments/`. They use the real Codex account.

**E1: yes.** A new process returned the exact ID we sent.

**E2: no unsafe case in 38 trials.** We stopped Codex between 0 and 4 seconds after sending a
prompt that runs `touch marker`.

| Our message in Codex's history | Trials | Command had run |
|---|---|---|
| Found | 17 | 6 |
| Not found | 21 | 0 |

- When Codex was force-killed, a new thread's message could be missing for up to 2.5 seconds
  after sending, even after `turn/started`.
- When its input was closed instead, as happens when a daemon dies, Codex saved the message in
  all 4 trials that waited at least 50 ms, and exited within 0.3 seconds.
- For a brand-new thread, "not found" can be the error `thread not loaded`.
- This is good evidence, not proof. It covers one command on one Codex version, and cannot show
  whether a model request had already been made.

**E3: mostly clean.** Each command runs in its own process group.

| How Codex is stopped | Its command |
|---|---|
| Daemon killed, or stdin closed | Stops |
| SIGTERM to Codex's group | Stops |
| SIGKILL to Codex's group | **Keeps running** |
| `turn/interrupt` | **Keeps running** (4 of 4 trials) |
| `turn/interrupt`, then `thread/backgroundTerminals/clean` | Stops (3 of 3) |

**E4: about 100 MB per idle process.** Codex itself is about 74 MB; the rest is helpers from the
owner's Codex plugins and MCP servers.

| Setup | Total |
|---|---|
| One thread, before its first turn | 100–108 MB |
| One thread, after a turn | about 125 MB |
| Three threads sharing a process | 145–159 MB |

Starting Codex and resuming a short thread took about 1.8 seconds. Long threads may take longer.

## Step 1: Codex (done 2026-12-27)

- [x] Run E1–E4
- [x] Requests checked against the schema
- [x] Replay tool and the recordings listed in [codex.md](codex.md#tests)
- [x] Session, store and thread actor
- [x] WebSocket API with a token
- [x] CLI: `hub daemon`, `new`, `send`, `watch`, `approve`, `stop`, `list`

A live check with real Codex passed all six parts: two threads at once, approval, stop (0.3 s, command
gone), closing when idle, resuming with memory intact, and a clean shutdown. The daemon used 3.4 MB
at start and 4.6 MB with two agents. That is a tiny workload, not the go/no-go test.

## Step 2: Crash recovery (done 2026-12-27)

- [x] Startup recovery, as in [recovery.md](recovery.md)
- [x] Record agent processes, and stop leftovers and their commands
- [x] Fake agent that counts prompts and commands
- [x] Tests for crash points C1–C7, 20 times in a row
- [x] Live test with real Codex

The live test killed the daemon at 7 moments and Codex at 4. All 11 passed: no command ran twice, nothing
was left running, and every turn was settled without needing review.

| Killed | Outcome |
|---|---|
| Daemon, up to 0.3 s after sending | Sent again, then completed |
| Daemon, 0.8 s or later | `interrupted` |
| Codex, up to 1.5 s after sending | Sent again, then completed |
| Codex, while its command ran | `interrupted`, command stopped |

A later run also passed 11 of 11, but the three earliest daemon kills ended as `interrupted`, because Codex
had saved the prompt before it exited. Both outcomes are correct.

## Go/no-go

Run the same work through agent-hub and T3 Code on the same Mac: 10 threads, 2 active, using
the fake agent where possible.

| Measure | Continue if |
|---|---|
| Daemon memory footprint | Under 60 MB, and under a fifth of T3's server |
| Disk writes | Under 5 times the size of the streamed text |
| Lost prompts, or commands run twice | None |
| Stop | Under 1 second when the agent responds |

The targets are proposals, not predictions. T3's server also does far more, so a lower number
shows what this design costs, not that T3 is badly built. Agent processes are measured
separately, since Rust cannot shrink them.

**If the memory or recovery targets fail, stop,** and put the effort into T3 Code upstream.

### Results (2026-12-27)

`experiments/bench.py hub` and `bench.py t3`, against the same pretend Codex (`bench_codex.py`), with no
client attached. T3 ran its production bundle with only Codex enabled. Each ran three times or more;
agent-hub's numbers are from the last three runs, after it moved to one shared process and saved text less
often.

| Measure | agent-hub | T3 Code | Target |
|---|---|---|---|
| Server memory, 10 threads open | 5 MB | 352–369 MB | Met |
| Written per byte of streamed text | 23–30 | 396–480 | **Missed** |
| Written per byte of command output | 1.2–1.3 | 4.5–4.7 | Met |
| Prompts lost or repeated | 0 | 0 | Met |
| Stop | under 0.03 s | 0.02–0.18 s | Met |
| CPU while 2 threads stream text | 0.4–0.5% | 5–8% | none set |
| After `kill -9`, 2 turns running | `interrupted` | Continued by itself | none set |

**Total memory with real Codex.** The target left out the agents, which cost more than the server. The
first version ran one Codex per thread and lost to T3, which shares one. So we changed to sharing.

| Ten threads open | Server | Codex | Total |
|---|---|---|---|
| agent-hub, one Codex per thread | 5 MB | about 1,170 MB | about 1,175 MB |
| T3 Code | about 355 MB | about 350 MB | about 705 MB |
| agent-hub, one shared Codex | 5 MB | about 350 MB | about 355 MB |

The server figures and Codex figures come from separate runs, and T3 itself was not run with real Codex.
Codex settles at 343–360 MB but goes higher for a few seconds after several turns: we saw 494 and 568 MB.

`experiments/live_shared.py` checks sharing against real Codex: ten threads in one process, stopping one
of two running commands, and killing Codex under two turns.

**Text writes** still miss the target, after a ninefold cut. We used to save every 100 ms, which wrote 217–235
bytes per byte of text. Saving every 2 seconds brought it to 0.4–0.5 MB for 20 seconds with two threads
streaming. SQLite writes whole 4 KB pages, so slow text cannot get near 5 without waiting much longer.

## Later

3. **Claude (done 2026-12-27).** See [claude.md](claude.md).
4. **ACP (Antigravity done 2026-12-27).** See [antigravity.md](antigravity.md). Other ACP agents, such as Kiro
   and fx, need their own flags and checks. We use a few messages, so no protocol crate.
5. **Delegation (done 2026-12-27).** See [delegation.md](delegation.md).
6. **Git worktrees (done 2026-12-27).** See [worktrees.md](worktrees.md).
7. **Desktop app (done 2026-12-27).** See [gui.md](gui.md).
8. **Importing sessions, and the map (done 2026-12-27).** See [gui.md](gui.md#import).
9. **Prompts while an agent works (done 2026-12-27).** See [gui.md](gui.md#while-an-agent-works).
10. **Choosing models (done 2026-12-28).** See [gui.md](gui.md#model-and-effort).
