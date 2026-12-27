# Desktop app

**Status:** built. `app/install.command` makes the Mac app.

A native Mac window for the daemon, in Rust with GPUI Kit. The command line stays.

## What it shows

- **Thread list,** in three groups: Needs you, Working, Finished. A delegated thread sits under the one that
  asked for it.
- **How many agents a thread started,** and how many of them work, in the list and above the conversation. It counts
  threads it delegated to, unless they are archived, and the provider's own subagents. What those start counts too,
  but only Claude tells.
- **Conversation,** live. Commands and file changes are one line each, and open on a click.
- **Colours for code:** code blocks, commands (also in approvals) and changed files, by their language. Added and
  removed lines have a tint as well. Output of commands, code blocks that name no language, and commands or changes over 60 KB stay
  plain. The languages are in `app/Cargo.toml`, the colours in `app/src/paint.rs`.
- **Approvals,** all in one place, and also above the prompt box of the thread they belong to. A parent thread
  shows its children's too. There is no "allow all" button.
- **New thread,** with agent, model, folder, access, worktree and delegation. Full access carries a warning.
- **Model and effort,** below the prompt box and in the form for a new thread. See below.
- **While an agent works,** the prompt box offers three ways: **Send now** (also Return) brings the prompt into the
  running work, **Queue** sends it afterwards, and **Run alongside** gives it to a copy. See below.
- **Turns with an unknown end** say so, and offer to send the prompt again. The app never does that by itself.
- **Plan usage,** at the bottom left: for each installed agent, how much of the 5-hour and the weekly limit is used.
  Blue, orange from 75%, red from 90%. Point at one for all its limits and when they reset, click to check again.
  See below.
- **Import:** makes threads of sessions from Claude, Codex or Antigravity. See below.
- **Map:** a button in the header of any thread that started agents, or was started by one. It shows the whole
  tree: delegated threads of every provider, and their providers' own subagents, with state and time. It
  changes as they work, and a click opens the thread. If several prompts started agents, each prompt gets a
  node. `hub map <thread>` prints the same.

"Allow for this session" is missing for Antigravity, which only offers "once".

## Import

`session.list` and `session.import`, or `hub sessions` and `hub import`. The agent's own copy is only read.
The next prompt continues that same session, with the access and model chosen here.

| | Lists | Notes |
|---|---|---|
| Claude | all, in about a second for 455 files | Hides sessions that a program started, unless asked |
| Codex | all, in about 3 seconds for 571 | Continues with the session's model. If that is gone, import again with another |
| Antigravity | one folder at a time, in about 5 seconds | The window fills in the open thread's folder, or the latest. No times for single turns. Cannot be read-only, or be imported twice |

Importing again adds the turns that were made elsewhere since. A session that is open in two places at once
can go wrong, so the window warns about those used in the last 15 minutes.

## The map

It is drawn from what the daemon stores: `thread.parent_turn`, and items of kind `agent` with their `parent`
and times (`thread.graph`). It shows who started whom, not which result went where: no provider reports that.
Codex and Antigravity tell only that a subagent started. Imported subagents have no times.

A dialog moves the focus to its first button a moment after it opens, so set the focus after `open_dialog`.

## While an agent works

**Send now** is `turn.send` with `now`, or `hub send --now`. The prompt is saved as an item of the running turn, with
the kind `prompt`, and then given to the agent.

| | How | When the agent sees it |
|---|---|---|
| Claude | A prompt on its stdin | After the running command. If it is already writing its last answer, as the next turn |
| Codex | `turn/steer` | At once. If the turn has just ended, Codex refuses, and it becomes the next turn |
| Antigravity | A second `session/prompt` | At once. It answers the first request early and works on under the second |

- **An item in progress** has not been taken up. **Completed** means that the agent has it. **Interrupted** means that
  it did not take it in this turn. If a turn has the same ID, it became that one.
- **One at a time.** Further prompts wait here until the agent has taken the one before.
- **A stop drops it,** like queued prompts. After a crash it is not sent again, because the agent may have seen it. The
  window then says so.

**Run alongside** is `thread.fork`, or `hub fork`. It copies the conversation as it is at that moment, with Claude's
`--fork-session`, Codex's `thread/fork` or Antigravity's `session/fork`. The first agent does not notice.

- **The copy is a thread of its own,** with the same agent, model and access. `forked_from` names where it came from.
- **It gets a new worktree,** made from the last commit, or works in the same folder. Uncommitted changes are not in a
  worktree.
- **Its first prompt starts with a note,** so that it leaves the first one's work alone. The window does not show it.
- **Both use your plan.**

`experiments/g1_send_now.py` and `g2_fork.py` show what the three agents do.

## Model and effort

The menus show what the agent itself offers to your account. The daemon asks it once and keeps the answer for 30 minutes.

| | Where the list comes from | How a conversation changes |
|---|---|---|
| Claude | The answer to `initialize` | `set_model`, and `apply_flag_settings` for the effort |
| Codex | `model/list` | `model` and `effort` in `turn/start` |
| Antigravity | `agy models` | `session/set_model`, or the options `model` and `thought_level` |

- **It counts from the next prompt on,** also for prompts that wait. A turn that runs keeps its model.
- **The agent and its background work stay.** Nothing starts again, and the new model knows the conversation.
- **A model that the agent refuses fails the prompt,** before any other model can answer it.
- **Your settings stay as they are.** The choice is saved with the thread only.
- **If the new model has no such effort,** the window chooses its highest.
- The first prompt after a change can cost more, since the new model reads the whole conversation again.

## Plan usage

`usage.get`, or `hub usage`. We ask each agent's own program, which needs no prompt. We never read a login.

| | How | Shows |
|---|---|---|
| Claude | `get_usage`, a request to a `claude` started for it, without hooks and MCP servers | 5 hours and week. Some models have a limit of their own |
| Codex | `account/rateLimits/read` | What the plan has. A free plan has one limit, of 30 days |
| Antigravity | `agy usage --json` | 5 hours and week for Gemini. Other models have limits apart, shown when you point at it |

- The biggest plan comes first and a free one last. Antigravity does not name its plan, so it counts as a usual paid one.
- A look takes 3 to 8 seconds. The daemon keeps an answer for 45 seconds.
- The window asks every minute, but only while it is in front.
- After a failure the last numbers stay, paler. The reason shows when you point at them.
- `get_usage` is not documented by Anthropic, so an update may break it.

## How it works

- **The app is only a client.** It uses the same WebSocket and token as `hub`, and keeps no data except window
  settings.
- **Closing the window does not stop any agent.** The app starts the daemon if none is running, as a process of
  its own, and leaves it running.
- It does that once, when it opens. If the daemon stops later, a button starts it again. **Agent Hub > Stop Daemon**
  asks first, and ends the agents' turns.
- Finder gives an app almost no settings, so the daemon gets those of a new terminal window: the app asks your login
  shell, for up to 30 s. Otherwise `codex`, `claude`, `agy` and their tools would not be found.
- What the daemon reports goes to `~/.agent-hub/daemon.log`. Above 5 MB it starts a new one and keeps the last.
- After a lost connection it reads everything again. It never sends a prompt twice: the turn's ID is made
  before sending, as the command line does.
- What is written stays in its box until the daemon has it. After a lost answer, sending the same text again
  uses the same ID. It is lost when the app quits.
- If the answer about a new thread is lost, the thread opens with its task in the box, not sent.
- **An approval shows all of what it allows,** with hidden and reordering characters written out. Its buttons rest
  for 0.7 s after the cards change, so a double click cannot answer the next one.
- **A Mac notification** tells when a thread needs an approval or ends while the app is in the background. A click
  opens the thread. It names the agent and the thread, not the command, because it can show on a locked screen.
- There is none for turns that you stopped, for the end of delegated threads, or when the app is not open.
- macOS asks whether the app may notify when you send your first prompt from it.
- It is a second crate in this repository, `app/`, so the daemon builds without GPUI.

**The provider's own subagents,** seen with real agents on 2026-12-27:

| Provider | What it reports |
|---|---|
| Claude | Start and end, also of subagents that a subagent starts |
| Antigravity | Only the start, so they never count as working |
| Codex | Not seen: it ran the commands itself when asked for subagents. The code follows its schema, and counts starts only |

## What the daemon offers it

Added for the app, and usable by any client:

| Request | What it gives |
|---|---|
| `hub.watch` | All threads that are not archived, then each one again whenever it changes: title, state, open approvals, times. New and archived threads come this way too |
| `thread.watch` | As before: a thread's latest turns, then every change. `more` says whether there are older turns |
| `thread.history` | The turns before a given one |
| `thread.graph` | The map: every thread and subagent in the tree that a thread is part of |
| `thread.fork` | Copies a thread and sends the copy a prompt. The same IDs again change nothing |
| `model.list` | The models that a provider offers, with their efforts |
| `thread.set_model` | Sets a thread's model and effort, from its next prompt on |
| `usage.get` | How much of each plan's limits is used. `fresh` looks again unless the answer is under 20 seconds old |
| `session.list` | A provider's own sessions, the last used first: 200 at most, and how many more there are |
| `session.import` | Makes a thread of one, or adds the turns it does not have |
| `item.output` | The end of what a command printed, in order, also while it runs |
| `hub.stop` | Ends the daemon and its agents, like Ctrl-C. `hub quit` uses it |
| `thread.archive` | Hides a finished thread and those it delegated to, or shows them again. A new prompt also brings it back |

- **One connection per watch.** A watch ends when its connection does. The app keeps one for the list and one for
  the open thread.
- **No gaps or repeats.** Answers that go with live events carry `seq`. Skip events up to that number, and add
  the later ones.
- After `lagged`, watch again. It means the client was too slow.
- A part of a thread has at most 20 turns and about 4 MB, but always one whole turn, and always every turn that is
  waiting or at work.
- A title is the first line of the first prompt, or of the task if another agent gave it.

## Order

1. The daemon additions, with tests. Done 2026-12-27.
2. A window that only reads: list and conversation. Done 2026-12-27.
3. Approvals, prompts, stop, retry and new threads. Done 2026-12-27.
4. Notifications, starting the daemon, and an installed app. Done 2026-12-27.
5. The number of agents, importing sessions, and the map. Done 2026-12-27.

**Installing:** the app holds both programs, `agent-hub` and `hub`. Its signature is only good for this Mac and changes
with each build, so macOS may ask again for access to folders after an update.

**Measured for step 2,** with invented threads (`app/examples/demo_daemon.rs`):

- **Text:** none lost or doubled when the daemon died three times while text arrived. A test repeats this.
- **Memory:** 106 MB with 8 threads listed and one open. 153 MB with 5,000 items loaded, in a debug build.
- **Scrolling through 5,000 items:** 4 to 6 ms a step at the median, 10 to 19 ms at the 95th percentile, 65 ms at
  worst, in a debug build. A release build was not timed.
- Rows that were never on screen have no known height, so the scroll bar is only a guess until then.

## Not in the first version

Editing files, a terminal, Git commits and merges, settings for the agents themselves, and use from another
computer.
