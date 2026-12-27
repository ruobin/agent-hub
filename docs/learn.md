# Learn the code

For a developer who is new here. Read it top to bottom with the code open. After part 3 you can follow any prompt
through the program. You need to know Rust with async. You do not need an account with any provider.

## 1. See it work

```bash
cargo test                                   # pretend agents and recordings, no account
cd app
cargo run --example demo_daemon -- /tmp/demo # invented threads; leave it running
AGENT_HUB_HOME=/tmp/demo cargo run           # in a second terminal: the window on them
```

Never point a daemon that you are changing at your real `~/.agent-hub`. Set `AGENT_HUB_HOME` to an empty folder.

## 2. The idea in five sentences

- A **daemon** runs the agents. The command line and the window are only clients of it.
- Each thread has one **actor**, a task that alone may change the thread. So there are no locks around a thread.
- An actor talks to its agent through two channels: `AgentCommand` out, `AgentEvent` in. An **adapter** turns these
  into the provider's own protocol.
- Everything is **saved before it happens**, in one SQLite file with one writer. So a crash at any point can be
  settled later.
- Clients get a **snapshot**, and then every change after it.

The words thread, turn, item and session have exact meanings. See [design.md](design.md#words).

## 3. Follow one prompt

This is the best hour you can spend. Open each place in turn:

| Step | Where | What to look for |
|---|---|---|
| 1. The user sends it | `src/main.rs` `Command::Send`, or `app/src/ui/prompt.rs` `send` | The client chooses the turn's ID, so that it can ask again safely |
| 2. The daemon hears it | `src/api.rs` `dispatch`, `"turn.send"` | Each request is a small struct and one call to `Hub` |
| 3. It finds the thread | `src/hub.rs` `send`, `ask`, `actor` | An actor starts when it is first needed |
| 4. The actor saves it | `src/actor.rs` `on_request`, `Request::Send` | `queued` is written before the client gets its answer |
| 5. It goes to the agent | `src/actor.rs` `next_turn` | `starting` is saved first, then `AgentCommand::StartTurn` leaves |
| 6. The adapter translates it | `src/claude/session.rs` `on_command` | One JSON line on the agent's stdin |
| 7. The answer comes back | the same file, `on_message` | Lines on stdout become `AgentEvent`s |
| 8. The actor saves that | `src/actor.rs` `on_event`, `flush`, `end_turn` | Text is collected for a moment, not written word by word |
| 9. Clients see it | `src/store.rs` `write`, `emit` | Events leave only after the database has them |
| 10. The window draws it | `app/src/link.rs`, then `app/src/state.rs` `apply`, then `app/src/ui.rs` `row` | `state.rs` knows nothing about drawing |

Now read [recovery.md](recovery.md) and `settle` in `src/actor.rs`. They say what happens if the program dies between
any two of these steps. That is the hardest part of the project, and the reason for most of its rules.

## 4. The files

Read them in this order. The bold ones hold most of the logic.

| File | What it is for |
|---|---|
| `src/model.rs` | The types that everyone shares. Start here |
| `src/agent.rs` | What the core and an adapter say to each other |
| **`src/actor.rs`** | One thread's life: prompts, events, stops, recovery |
| **`src/store.rs`** | The database: tables, migrations, queries, and events to clients |
| `src/hub.rs` | Finds or starts actors. Everything that concerns more than one thread |
| `src/api.rs`, `src/client.rs` | The WebSocket, from both sides |
| `src/providers.rs` | Picks the adapter. The only place in the core that asks which provider it is |
| `src/claude/`, `src/codex/`, `src/acp/` | The adapters. In each, `protocol.rs` has the messages, `session.rs` the running agent, and `history.rs` what the agent saved itself |
| `src/child.rs`, `src/process.rs` | Starting programs, and making sure that nothing they started stays behind |
| `src/delegation.rs`, `src/mcp.rs` | Tools that let one agent give work to another |
| `src/worktree.rs`, `src/sessions.rs`, `src/usage.rs`, `src/output.rs` | One feature each |
| `src/main.rs` | The command line |
| `app/src/link.rs` | The window's connection, on a thread of its own |
| `app/src/state.rs` | What the window knows |
| **`app/src/ui.rs`**, `app/src/ui/` | What it draws, one file for each part |

Of the adapters, read Claude's first. Codex adds one process that all its threads share (`src/codex/server.rs`).

## 5. How it is tested

| Tests | What they do |
|---|---|
| `tests/crash.rs` | Start the real daemon with pretend agents, kill either at a chosen point, and check the result. Most run once for each provider, through `with_all!` |
| `tests/replay.rs` | Play recorded Codex sessions |
| `tests/schema.rs` | Check our messages against Codex's own schemas |
| `app/tests/ui.rs` | Click and type in a window without a screen |
| `experiments/live_*.py` | The same against real agents. They use a little of your plans |

The pretend agents are `src/bin/fake_*.rs`. A file named `mode` tells them how to behave, such as
`lose the prompt and die`. `crash_point` in `src/process.rs` marks where a test can kill the daemon.

**Before you write an adapter feature, ask the real agent.** The providers' protocols are thinly documented, and
several guesses were wrong. Each script in `experiments/` answers one such question.

## 6. Where to change what

| You want to | Go to |
|---|---|
| Add a request | A method in `src/hub.rs`, an arm in `dispatch` in `src/api.rs`, a command in `src/main.rs`, a row in [gui.md](gui.md) |
| Make a thread do something new | A variant of `Request` in `src/actor.rs` |
| Tell the agent something new | A variant of `AgentCommand`. The compiler then shows the three adapters to change |
| Save something new | A new entry at the end of the migrations in `src/store.rs`. Never change an old one |
| Support another provider | [design.md](design.md#adapter-interface), then `src/providers.rs` |
| Change a colour | `set_theme` and `colors` in `app/src/ui.rs`, or `app/src/paint.rs` for code |

A good example to copy is choosing a model. Search for `set_model` and `Choice`: it goes through every layer and is
small in each.

## 7. Rules that are easy to break

- **Save first, then act.** `queued` must always mean "never sent".
- **Never send a prompt twice** unless it is certain that the agent did not get it. If in doubt, use `needs_review`.
- **Only the actor changes its thread.** Others ask it with a `Request`.
- **Do not wait for an agent inside the store.** It has one thread for everyone.
- **A process is ours only if its ID and its start time match.** The system uses IDs again.
- **Never read or store a provider's login.** Their own programs do that.
- **What an agent prints is not to be trusted.** Show it through `plain`, or `exact` where the user decides.

## 8. Try it yourself

Each of these is small, and each teaches one layer. Undo your changes afterwards.

1. Show the number of turns in `hub list`. (`ThreadSummary` in `src/model.rs`, `summary` in `src/store.rs`)
2. Add a mode to `fake_claude.rs` that ends a turn with an error, and a test in `tests/crash.rs` that expects `failed`.
3. Read the test `c3_before_the_prompt_is_written` in `tests/crash.rs`. Which row of the table in
   [recovery.md](recovery.md) does it check? Follow `settle` and `lost_prompt` in `src/actor.rs` to see why the prompt is
   sent again. (Nothing to change)
4. Give the window a button that copies the thread's ID. (`header` in `app/src/ui.rs`)

## 9. Read next

[design.md](design.md) for the reasons, [recovery.md](recovery.md) for crashes, and [claude.md](claude.md),
[codex.md](codex.md) or [antigravity.md](antigravity.md) for the provider you work on. Before you commit, run in both
`.` and `app/`: `cargo fmt`, `cargo clippy --all-targets`, `cargo test`.
